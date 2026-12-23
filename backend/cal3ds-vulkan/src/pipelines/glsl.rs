// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: GLSL to SPIR-V on the device (`CompileGLSL` of `vk_shader_util.cpp`), with naga.
//!
//! naga reads less than glslang does. What it lacks and the shaders of the emulator or of post-processing presets use
//! is taken care of in three places:
//!
//! - Combined image samplers are rewritten in the source to a texture and a sampler ([`Rewritten`]), tables get their
//!   size, and flags in uniform blocks become numbers.
//! - Arrays of them, `textureGather`, functions that end without a value or call one that comes later, and an invariant
//!   position are mended in naga's module ([`mend`]).
//! - Texel buffers, input attachments, atomic compare-and-swap on images, interlocks and barycentric coordinates become
//!   calls of functions that naga sees an empty shell of. [`super::spirv`] writes their bodies.
//!
//! What stays out: geometry shaders, arrays of samplers as parameters of functions, `gl_FragStencilRefARB`, buffers that
//! are only written, and one name for samplers of several types by `#if`.

use super::spirv::{Place, Shell, ShellKind, fill_shells};
use ash::vk;
use naga::{AddressSpace, Expression, Handle, Module, Type, TypeInner};
use std::collections::HashMap;
use std::fmt::Write;

pub(super) fn compile(source: &str, stage: vk::ShaderStageFlags, defines: &[(&str, &str)]) -> Result<Vec<u32>, String> {
    let stage = match stage {
        vk::ShaderStageFlags::VERTEX => naga::ShaderStage::Vertex,
        vk::ShaderStageFlags::FRAGMENT => naga::ShaderStage::Fragment,
        vk::ShaderStageFlags::COMPUTE => naga::ShaderStage::Compute,
        other => return Err(format!("naga compiles no {other:?} shaders")),
    };
    let result = Rewritten::new(source, stage, defines).and_then(|rewritten| {
        // It panics on some faulty shaders.
        std::panic::catch_unwind(|| to_spirv(&rewritten, stage)).unwrap_or_else(|_| Err("naga panicked".into()))
    });
    result.inspect_err(|error| {
        log::info!(target: "Render.Vulkan", "Shader Info Log:\n{error}");
        log::info!(target: "Render.Vulkan", "Shader Source:\n{source}");
    })
}

fn to_spirv(shader: &Rewritten, stage: naga::ShaderStage) -> Result<Vec<u32>, String> {
    use naga::back::spv;
    use naga::valid::{Capabilities, ValidationFlags, Validator};
    let options = naga::front::glsl::Options::from(stage);
    let mut module = naga::front::glsl::Frontend::default()
        .parse(&options, &shader.source)
        .map_err(|error| error.emit_to_string(&shader.source))?;
    mend(&mut module, &shader.position)?;
    // A texture and its sampler are at one binding, which naga takes for a mistake.
    let info = Validator::new(ValidationFlags::all() - ValidationFlags::BINDINGS, Capabilities::all())
        .validate(&module)
        .map_err(|error| error.emit_to_string(&shader.source))?;
    let options = spv::Options {
        // What glslang is asked for.
        lang_version: (1, 3),
        // For the names, by which the shells are found. None of the others: the shaders are Vulkan's already.
        flags: spv::WriterFlags::DEBUG,
        force_loop_bounding: false,
        zero_initialize_workgroup_memory: spv::ZeroInitializeWorkgroupMemoryMode::None,
        ..Default::default()
    };
    let entry = spv::PipelineOptions { shader_stage: stage, entry_point: "main".into() };
    let words = spv::write_vec(&module, &info, &options, Some(&entry)).map_err(|error| error.to_string())?;
    fill_shells(words, &shader.shells)
}

fn mend(module: &mut Module, position: &Position) -> Result<(), String> {
    let arrays = mend_arrays(module);
    mend_order(module)?;
    mend_position(module, position);
    let Module { functions, entry_points, .. } = module;
    let functions = functions.iter_mut().map(|(_, function)| function);
    for function in functions.chain(entry_points.iter_mut().map(|entry| &mut entry.function)) {
        let handles: Vec<_> = function.expressions.iter().map(|(handle, _)| handle).collect();
        for handle in handles {
            mend_element(&mut function.expressions, handle, &arrays);
            mend_gather(&mut function.expressions, handle)?;
        }
        // Undefined in GLSL if it comes to that, and an error for naga.
        if let Some(result) = &function.result {
            let zero = function.expressions.append(Expression::ZeroValue(result.ty), naga::Span::UNDEFINED);
            mend_returns(&mut function.body, zero);
        }
    }
    Ok(())
}
/// naga's front end makes an ordinary array of a `uniform texture2D name[3]`, which none of its back ends takes. The
/// right type is there, only nothing in GLSL makes one.
fn mend_arrays(module: &mut Module) -> Vec<Handle<naga::GlobalVariable>> {
    let mut arrays = Vec::new();
    for (global, variable) in module.global_variables.iter_mut() {
        let (base, size) = match module.types[variable.ty].inner {
            TypeInner::Array { base, size, .. } | TypeInner::BindingArray { base, size } => (base, size),
            _ => continue,
        };
        if matches!(module.types[base].inner, TypeInner::Image { .. } | TypeInner::Sampler { .. }) {
            variable.space = AddressSpace::Handle;
            arrays.push(global);
            let mended = Type { name: None, inner: TypeInner::BindingArray { base, size } };
            // Several can have the same.
            if module.types[variable.ty] != mended {
                module.types.replace(variable.ty, mended);
            }
        }
    }
    arrays
}
/// naga's front end has functions in the order in which they are declared, and the rest of it wants each behind those that
/// it calls.
fn mend_order(module: &mut Module) -> Result<(), String> {
    use naga::Function;
    type Placed = HashMap<Handle<Function>, Option<Handle<Function>>>;
    fn place(
        handle: Handle<Function>,
        from: &naga::Arena<Function>,
        to: &mut naga::Arena<Function>,
        placed: &mut Placed,
    ) -> Result<(), String> {
        match placed.get(&handle) {
            Some(Some(_)) => return Ok(()),
            Some(None) => return Err("a function calls itself".into()),
            None => drop(placed.insert(handle, None)),
        }
        let mut function = from[handle].clone();
        let mut result = Ok(());
        each_callee(&mut function, &mut |callee| {
            if result.is_ok() {
                result = place(*callee, from, to, placed);
            }
            if let Some(Some(now)) = placed.get(callee) {
                *callee = *now;
            }
        });
        result?;
        placed.insert(handle, Some(to.append(function, from.get_span(handle))));
        Ok(())
    }
    let (from, mut to, mut placed) = (std::mem::take(&mut module.functions), naga::Arena::new(), Placed::new());
    for (handle, _) in from.iter() {
        place(handle, &from, &mut to, &mut placed)?;
    }
    for entry in &mut module.entry_points {
        each_callee(&mut entry.function, &mut |callee| *callee = placed[callee].expect("all have a place"));
    }
    module.functions = to;
    Ok(())
}
fn each_callee(function: &mut naga::Function, f: &mut dyn FnMut(&mut Handle<naga::Function>)) {
    use naga::Statement;
    fn in_block(block: &mut naga::Block, f: &mut dyn FnMut(&mut Handle<naga::Function>)) {
        for statement in block.iter_mut() {
            match statement {
                Statement::Call { function, .. } => f(function),
                Statement::Block(block) => in_block(block, f),
                Statement::If { accept, reject, .. } => {
                    in_block(accept, f);
                    in_block(reject, f);
                }
                Statement::Switch { cases, .. } => cases.iter_mut().for_each(|case| in_block(&mut case.body, f)),
                Statement::Loop { body, continuing, .. } => {
                    in_block(body, f);
                    in_block(continuing, f);
                }
                _ => {}
            }
        }
    }
    in_block(&mut function.body, f);
    let handles: Vec<_> = function.expressions.iter().map(|(handle, _)| handle).collect();
    for handle in handles {
        if let Expression::CallResult(function) = &mut function.expressions[handle] {
            f(function);
        }
    }
}
/// Puts back what [`Position`] took out of the source.
fn mend_position(module: &mut Module, position: &Position) {
    let types: Vec<_> = module.types.iter().map(|(handle, ty)| (handle, ty.clone())).collect();
    for (handle, mut ty) in types {
        let was = ty.clone();
        match &mut ty.inner {
            // What the shader puts out. The clip distances come before it in the list, and take more room now.
            TypeInner::Struct { members, span } if members.iter().all(|member| member.binding.is_some()) => {
                *span = 0;
                for member in members {
                    if let Some(naga::Binding::BuiltIn(naga::BuiltIn::Position { invariant })) = &mut member.binding {
                        *invariant = position.is_invariant;
                    }
                    member.offset = *span;
                    *span += module.types[member.ty].inner.size(module.to_ctx());
                }
            }
            // naga gives the clip distances no size.
            TypeInner::Array { size: size @ naga::ArraySize::Dynamic, .. } => {
                *size = position.clip_distances.map_or(*size, naga::ArraySize::Constant);
            }
            _ => {}
        }
        if ty != was {
            module.types.replace(handle, ty);
        }
    }
}
/// An element of such an array is a texture, where an element of the ordinary array is a pointer that is loaded.
fn mend_element(
    expressions: &mut naga::Arena<Expression>,
    handle: Handle<Expression>,
    arrays: &[Handle<naga::GlobalVariable>],
) {
    let Expression::Load { pointer } = expressions[handle] else { return };
    let element = expressions[pointer].clone();
    let (Expression::Access { base, .. } | Expression::AccessIndex { base, .. }) = element else { return };
    if matches!(expressions[base], Expression::GlobalVariable(global) if arrays.contains(&global)) {
        expressions[handle] = element;
    }
}
/// The gradient that says that a `textureGrad` was a `textureGather`. The other gradient is the component then.
const GATHER: f32 = -7919.0;
/// naga's front end has no `textureGather`, the rest of it does.
fn mend_gather(expressions: &mut naga::Arena<Expression>, handle: Handle<Expression>) -> Result<(), String> {
    use naga::{Literal, SampleLevel, SwizzleComponent};
    let value = |mut at: Handle<Expression>| {
        loop {
            at = match &expressions[at] {
                Expression::Splat { value, .. } => *value,
                Expression::As { expr, .. } => *expr,
                Expression::Compose { components, .. } => components[0],
                Expression::Unary { op: naga::UnaryOperator::Negate, expr } => match expressions[*expr] {
                    Expression::Literal(Literal::F32(value)) => return Some(-value),
                    _ => return None,
                },
                Expression::Literal(Literal::F32(value)) => return Some(*value),
                Expression::Literal(Literal::I32(value)) => return Some(*value as f32),
                Expression::Literal(Literal::U32(value)) => return Some(*value as f32),
                _ => return None,
            }
        }
    };
    let Expression::ImageSample { level: SampleLevel::Gradient { x, y }, .. } = expressions[handle] else {
        return Ok(());
    };
    if value(x) != Some(GATHER) {
        return Ok(());
    }
    let component = value(y).filter(|component| *component >= 0.0);
    let component = component.and_then(|component| SwizzleComponent::XYZW.get(component as usize).copied());
    let component = component.ok_or("the component of a textureGather is no constant from 0 to 3")?;
    if let Expression::ImageSample { level, gather, .. } = &mut expressions[handle] {
        (*level, *gather) = (SampleLevel::Zero, Some(component));
    }
    Ok(())
}
fn mend_returns(block: &mut naga::Block, zero: Handle<Expression>) {
    use naga::Statement;
    for statement in block.iter_mut() {
        match statement {
            Statement::Return { value } => {
                value.get_or_insert(zero);
            }
            Statement::Block(block) => mend_returns(block, zero),
            Statement::If { accept, reject, .. } => {
                mend_returns(accept, zero);
                mend_returns(reject, zero);
            }
            Statement::Switch { cases, .. } => cases.iter_mut().for_each(|case| mend_returns(&mut case.body, zero)),
            Statement::Loop { body, continuing, .. } => {
                mend_returns(body, zero);
                mend_returns(continuing, zero);
            }
            _ => {}
        }
    }
}

struct Rewritten {
    source: String,
    position: Position,
    shells: Vec<Shell>,
}
/// What `out gl_PerVertex { invariant vec4 gl_Position; float gl_ClipDistance[2]; };` says. naga takes the block for one
/// like any other, and has the two without it.
#[derive(Default)]
struct Position {
    is_invariant: bool,
    clip_distances: Option<std::num::NonZeroU32>,
}
impl Position {
    fn take(tokens: &mut Vec<&str>) -> Result<Self, String> {
        let words: Vec<_> = (0..tokens.len()).filter(|&at| !is_space(tokens[at])).collect();
        let is_block = |words: &[usize]| [0, 1, 2].map(|n| tokens[words[n]]) == ["out", "gl_PerVertex", "{"];
        let Some(begin) = words.windows(3).position(is_block) else { return Ok(Self::default()) };
        let length = words[begin..].iter().position(|&at| tokens[at] == "}").ok_or("a block is not closed")?;
        let block: Vec<_> = words[begin..begin + length].iter().map(|&at| tokens[at]).collect();
        let count = block.iter().position(|word| *word == "gl_ClipDistance").and_then(|at| block.get(at + 2));
        let position = Self {
            is_invariant: block.contains(&"invariant"),
            clip_distances: count.and_then(|count| count.parse().ok()),
        };
        // With the semicolon.
        let end = words.get(begin + length + 1).ok_or("a block has no end")?;
        tokens.drain(words[begin]..=*end);
        Ok(position)
    }
}

/// A sampler that became a texture and a sampler.
struct Sampler {
    name: String,
    /// `sampler2D` and the like, which puts the two together again.
    constructor: String,
    array: bool,
}

impl Rewritten {
    fn new(source: &str, stage: naga::ShaderStage, defines: &[(&str, &str)]) -> Result<Self, String> {
        let mut tokens = tokens(source);
        let mut version = "#version 450 core\n".to_owned();
        // Extensions say nothing to naga, and have to come before any code: the shells are.
        let mut at = 0;
        while at < tokens.len() {
            if tokens[at] != "#" || !starts_line(&tokens, at) {
                at += 1;
                continue;
            }
            let word = next(&tokens, at).map_or("", |at| tokens[at]);
            let end = (at..tokens.len()).find(|&at| tokens[at].contains('\n')).unwrap_or(tokens.len());
            match word {
                "version" => version = tokens.drain(at..end).collect::<String>() + "\n",
                "extension" => drop(tokens.drain(at..end)),
                _ => at = end,
            }
        }

        let position = Position::take(&mut tokens)?;
        let counts = table_sizes(&tokens)?;
        for (at, count) in counts.iter().rev() {
            tokens.insert(*at, count);
        }
        if stage == naga::ShaderStage::Vertex && !tokens.contains(&"gl_Position") {
            // A geometry shader comes after it. naga wants a position all the same.
            let main = tokens.iter().position(|token| *token == "main").ok_or("there is no main")?;
            let body = tokens[main..].iter().position(|token| *token == "{").ok_or("main has no body")?;
            tokens.insert(main + body + 1, "gl_Position = vec4(0.0);");
        }
        let tokens = flags_as_numbers(&tokens);
        let tokens: Vec<_> = tokens.iter().map(String::as_str).collect();
        let (body, samplers, mut shells) = take_declarations(&tokens)?;
        let mut uses = Uses { samplers, shells, ..Default::default() };
        let body = uses.replace(&self::tokens(&body))?;
        shells = uses.shells;
        let mut source = version;
        for (name, value) in defines {
            writeln!(source, "#define {name} {value}").expect("a string");
        }
        for shell in &shells {
            source += &shell.glsl();
        }
        source += &body;
        Ok(Self { source, position, shells })
    }
}

/// `bool` in uniform blocks without a name, where naga has only numbers.
fn flags_as_numbers(tokens: &[&str]) -> Vec<String> {
    let (mut result, mut flags): (Vec<String>, _) = (tokens.iter().map(|&token| token.into()).collect(), Vec::new());
    let words: Vec<_> = (0..tokens.len()).filter(|&at| !is_space(tokens[at])).collect();
    let mut in_block = false;
    for words in words.windows(3) {
        match [tokens[words[0]], tokens[words[1]], tokens[words[2]]] {
            ["uniform", _, "{"] => in_block = true,
            [_, _, "}"] => in_block = false,
            ["bool", name, ";"] if in_block => {
                result[words[0]] = "uint".into();
                flags.push((name, words[1]));
            }
            _ => {}
        }
    }
    for &at in &words {
        let Some((name, declared)) = flags.iter().find(|(name, _)| *name == tokens[at]) else { continue };
        if at == *declared {
            result[at] = format!("{name}_cal3ds_n");
        } else if previous(tokens, at).is_none_or(|before| tokens[before] != ".") {
            result[at] = format!("({name}_cal3ds_n != 0u)");
        }
    }
    result
}
/// What is missing in `int table[] = int[](1, 2, 3)`, and where. naga wants to be told.
fn table_sizes(tokens: &[&str]) -> Result<Vec<(usize, String)>, String> {
    let mut sizes = Vec::new();
    // The empty brackets of a name, until its value comes.
    let mut named = None;
    for at in 0..tokens.len() {
        if tokens[at] == ";" {
            named = None;
        }
        let Some(close) = next(tokens, at).filter(|&close| tokens[at] == "[" && tokens[close] == "]") else {
            continue;
        };
        match next(tokens, close).map(|after| (after, tokens[after])) {
            Some((_, "=")) => named = Some(close),
            Some((open, "(")) => {
                let count = split_arguments(&tokens[open + 1..closing(tokens, open)?]).count().to_string();
                sizes.extend(named.take().map(|name| (name, count.clone())));
                sizes.push((close, count));
            }
            _ => {}
        }
    }
    Ok(sizes)
}

/// Words, runs of white space, and everything else one by one. Comments become white space.
fn tokens(source: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut rest = source;
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    while let Some(first) = rest.chars().next() {
        let length = if rest.starts_with("//") {
            rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
            continue;
        } else if rest.starts_with("/*") {
            let end = rest[2..].find("*/").map_or(rest.len(), |at| at + 4);
            rest = &rest[end..];
            result.push(" ");
            continue;
        } else if is_word(first) {
            rest.find(|c| !is_word(c)).unwrap_or(rest.len())
        } else if first.is_whitespace() {
            rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len())
        } else {
            first.len_utf8()
        };
        // naga does not know them everywhere that GLSL has them, and does nothing with them.
        if !matches!(&rest[..length], "highp" | "mediump" | "lowp") {
            result.push(&rest[..length]);
        }
        rest = &rest[length..];
    }
    result
}
fn is_space(token: &str) -> bool {
    token.starts_with(char::is_whitespace)
}
fn next(tokens: &[&str], at: usize) -> Option<usize> {
    (at + 1..tokens.len()).find(|&at| !is_space(tokens[at]))
}
fn previous(tokens: &[&str], at: usize) -> Option<usize> {
    (0..at).rev().find(|&at| !is_space(tokens[at]))
}
fn starts_line(tokens: &[&str], at: usize) -> bool {
    at == 0 || tokens[at - 1].contains('\n') || at == 1 && is_space(tokens[0])
}
/// Where the bracket at `open` is closed.
fn closing(tokens: &[&str], open: usize) -> Result<usize, String> {
    let mut depth = 0;
    for (at, token) in tokens.iter().enumerate().skip(open) {
        match *token {
            "(" | "[" => depth += 1,
            ")" | "]" => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Ok(at);
        }
    }
    Err(format!("a bracket is not closed after {:?}", tokens[open..].iter().take(20).copied().collect::<String>()))
}

/// The source with declarations of what stands for what naga does not know, instead of its own.
fn take_declarations(tokens: &[&str]) -> Result<(String, Vec<Sampler>, Vec<Shell>), String> {
    let (mut result, mut samplers, mut shells) = (String::new(), Vec::new(), Vec::new());
    // Of what is not in the result yet: from the end of the statement or line before.
    let mut start = 0;
    for at in 0..tokens.len() {
        let ends_line = tokens[at].contains('\n') && !tokens[start..at].contains(&"layout");
        if !ends_line && !matches!(tokens[at], ";" | "{" | "}") {
            continue;
        }
        let statement = &tokens[std::mem::replace(&mut start, at + 1)..=at];
        let words: Vec<_> = statement.iter().copied().filter(|token| !is_space(token)).collect();
        if words.first() == Some(&"precision") {
            continue;
        }
        let declared = Declared::read(&words);
        let Some(Declared { layout, kind, name, count }) = declared else {
            result.extend(statement.iter().copied());
            continue;
        };
        if kind == "subpassInput" {
            let index = value(&layout, "input_attachment_index").unwrap_or(0);
            shells.push(Shell { name: name.into(), kind: ShellKind::InputAttachment(place(&layout)?, index) });
        } else if kind == "pervertex" {
            let location = value(&layout, "location").ok_or("an input has no location")?;
            shells.push(Shell { name: name.into(), kind: ShellKind::PerVertex(location) });
        } else if kind == "samplerBuffer" {
            shells.push(Shell { name: name.into(), kind: ShellKind::TexelBuffer(place(&layout)?) });
        } else if let Some((texture, sampler)) = split_sampler(kind) {
            let array = count.map_or(String::new(), |count| format!("[{count}]"));
            samplers.push(Sampler { name: name.into(), constructor: kind.into(), array: count.is_some() });
            let layout = layout.concat();
            // On one line, to keep the numbers of lines in messages.
            write!(
                result,
                "layout({layout}) uniform {texture} {name}_cal3ds_t{array}; \
                 layout({layout}) uniform {sampler} {name}_cal3ds_s{array};"
            )
            .expect("a string");
        } else {
            result.extend(statement.iter().copied());
        }
    }
    result.extend(tokens[start..].iter().copied());
    Ok((result, samplers, shells))
}
/// `layout(..) uniform highp sampler2D name[3];`, or the input `layout(..) in pervertexEXT vec4 name[];`
struct Declared<'a> {
    layout: Vec<&'a str>,
    kind: &'a str,
    name: &'a str,
    count: Option<&'a str>,
}
impl<'a> Declared<'a> {
    fn read(words: &[&'a str]) -> Option<Self> {
        let begin = words.iter().position(|word| *word == "layout")?;
        let end = closing(words, begin + 1).ok()?;
        let layout = words[begin + 2..end].to_vec();
        let words: Vec<_> = words[end + 1..]
            .iter()
            .copied()
            .filter(|word| !matches!(*word, "readonly" | "restrict" | "coherent"))
            .collect();
        match words[..] {
            ["uniform", kind, name, ";"] => Some(Self { layout, kind, name, count: None }),
            ["uniform", kind, name, "[", count, "]", ";"] => Some(Self { layout, kind, name, count: Some(count) }),
            ["in", "pervertex" | "pervertexEXT" | "pervertexNV", "vec4", name, "[", "]", ";"] => {
                Some(Self { layout, kind: "pervertex", name, count: None })
            }
            _ => None,
        }
    }
}
fn value(layout: &[&str], name: &str) -> Option<u32> {
    let at = layout.iter().position(|word| *word == name)?;
    layout.get(at + 2)?.parse().ok()
}
fn place(layout: &[&str]) -> Result<Place, String> {
    let binding = value(layout, "binding").ok_or("a uniform has no binding")?;
    Ok(Place { set: value(layout, "set").unwrap_or(0), binding })
}

/// The kind of sampler, taken apart: `usampler2D` is a `utexture2D` and a `sampler`.
fn split_sampler(kind: &str) -> Option<(String, &'static str)> {
    let (prefix, shape) = kind.split_once("sampler").filter(|(_, shape)| !shape.is_empty())?;
    if !matches!(prefix, "" | "i" | "u") || !shape.starts_with(|c: char| c.is_ascii_digit() || c == 'C') {
        return None;
    }
    let sampler = if shape.ends_with("Shadow") { "samplerShadow" } else { "sampler" };
    Some((format!("{prefix}texture{}", shape.trim_end_matches("Shadow")), sampler))
}

/// Puts in what is called instead of resources and of functions that naga does not know. Also within `#define`.
#[derive(Default)]
struct Uses {
    samplers: Vec<Sampler>,
    /// Of the function that is read.
    parameters: Vec<Sampler>,
    /// Functions with samplers as parameters.
    takes_samplers: Vec<String>,
    shells: Vec<Shell>,
}
impl Uses {
    fn shell(&self, name: &str) -> Option<String> {
        self.shells.iter().find(|shell| shell.name == name && !name.is_empty()).map(Shell::function)
    }
    fn replace(&mut self, tokens: &[&str]) -> Result<String, String> {
        let mut result = String::new();
        let mut at = 0;
        // What is before each bracket that is open.
        let mut calls: Vec<&str> = Vec::new();
        let mut blocks = 0;
        while at < tokens.len() {
            let token = tokens[at];
            let before = previous(tokens, at).map_or("", |at| tokens[at]);
            let after = next(tokens, at);
            match token {
                "(" => calls.push(before),
                ")" => drop(calls.pop()),
                "{" => blocks += 1,
                "}" => blocks -= 1,
                _ => {}
            }
            if blocks == 0 && matches!(token, "}" | ";") {
                self.parameters.clear();
            }
            // A call whose first argument names a resource.
            let open = after.filter(|&open| tokens[open] == "(");
            let argument = open.and_then(|open| next(tokens, open));

            let sampler = self.parameters.iter().chain(&self.samplers).find(|sampler| sampler.name == token);
            if let Some(Sampler { name, constructor, array }) = sampler.filter(|_| before != ".") {
                let (name, constructor) = (name.clone(), constructor.clone());
                let mut index = String::new();
                if let Some(open) = after.filter(|&open| *array && tokens[open] == "[") {
                    let close = closing(tokens, open)?;
                    index = format!("[{}]", self.replace(&tokens[open + 1..close])?);
                    at = close;
                }
                let both = format!("{name}_cal3ds_t{index}, {name}_cal3ds_s{index}");
                if calls.last().is_some_and(|call| self.takes_samplers.iter().any(|takes| takes == call)) {
                    result += &both;
                } else {
                    write!(result, "{constructor}({both})").expect("a string");
                }
            } else if let (Some((texture, kind)), Some(name), "(" | "," | "in" | "const", [function]) =
                (split_sampler(token), after, before, &calls[..])
                && blocks == 0
            {
                let name = tokens[name];
                write!(result, "{texture} {name}_cal3ds_t, {kind} {name}_cal3ds_s").expect("a string");
                self.parameters.push(Sampler { name: name.into(), constructor: token.into(), array: false });
                self.takes_samplers.push((*function).into());
                at = after.expect("there is a name");
            } else if let ("textureGather" | "textureGatherOffset", Some(open)) = (token, open) {
                let close = closing(tokens, open)?;
                let arguments: Vec<_> = split_arguments(&tokens[open + 1..close])
                    .map(|part| self.replace(part))
                    .collect::<Result<_, _>>()?;
                let has_offset = token == "textureGatherOffset";
                let (name, offset, component) = match &arguments[..] {
                    [_, _, offset, rest @ ..] if has_offset => ("textureGradOffset", format!(", {offset}"), rest),
                    [_, _, rest @ ..] if !has_offset => ("textureGrad", String::new(), rest),
                    _ => return Err(format!("{token} has too few arguments")),
                };
                let component = component.first().map_or("0", |component| component.trim());
                let [sampler, coordinate] = [&arguments[0], &arguments[1]];
                write!(result, "{name}({sampler}, {coordinate}, vec2({GATHER:?}), vec2({component}){offset})")
                    .expect("a string");
                at = close;
            } else if let ("texelFetch" | "imageAtomicCompSwap", Some(argument)) = (token, argument)
                && (token == "imageAtomicCompSwap" || self.shell(tokens[argument]).is_some())
            {
                let name = tokens[argument];
                if self.shell(name).is_none() {
                    self.shells.push(Shell { name: name.into(), kind: ShellKind::CompareAndSwap });
                }
                result += &self.shell(name).expect("it is there now");
                result.push('(');
                calls.push(token);
                at = next(tokens, argument).filter(|&at| tokens[at] == ",").ok_or("an argument is missing")?;
            } else if let ("subpassLoad", Some(argument)) = (token, argument) {
                result += &self.shell(tokens[argument]).ok_or("not an input attachment")?;
                result.push('(');
                calls.push(token);
                at = argument;
            } else if let Some(function) = self.shell(token)
                && let Some(open) = after.filter(|&open| tokens[open] == "[")
            {
                let close = closing(tokens, open)?;
                let index = self.replace(&tokens[open + 1..close])?;
                write!(result, "{function}({index})").expect("a string");
                at = close;
            } else {
                let (kind, call) = match token {
                    "beginInvocationInterlockARB" | "beginInvocationInterlockNV" => (ShellKind::BeginInterlock, ""),
                    "endInvocationInterlockARB" | "endInvocationInterlockNV" => (ShellKind::EndInterlock, ""),
                    "gl_BaryCoordEXT" | "gl_BaryCoordNV" => (ShellKind::Barycentric, "()"),
                    _ => {
                        result += token;
                        at += 1;
                        continue;
                    }
                };
                let new = Shell { name: String::new(), kind };
                result += &new.function();
                result += call;
                if !self.shells.contains(&new) {
                    self.shells.push(new);
                }
            }
            at += 1;
        }
        Ok(result)
    }
}
fn split_arguments<'a>(tokens: &'a [&'a str]) -> impl Iterator<Item = &'a [&'a str]> {
    let mut depth = 0;
    tokens.split(move |token| {
        match *token {
            "(" | "[" => depth += 1,
            ")" | "]" => depth -= 1,
            _ => {}
        }
        depth == 0 && *token == ","
    })
}

#[cfg(test)]
mod tests;
