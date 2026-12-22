// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: writes the bodies of functions whose GLSL naga cannot compile into the SPIR-V it made.

use std::collections::HashMap;

/// Descriptor of a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub set: u32,
    pub binding: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShellKind {
    /// `texelFetch` from a `samplerBuffer`.
    TexelBuffer(Place),
    /// `subpassLoad`, and the index of the attachment.
    InputAttachment(Place, u32),
    /// `imageAtomicCompSwap` on a `r32ui` image.
    CompareAndSwap,
    /// A vertex's own value of a fragment shader's input at this location.
    PerVertex(u32),
    Barycentric,
    BeginInterlock,
    EndInterlock,
}
/// A function that naga compiles without a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shell {
    /// Of the resource, empty if there is none.
    pub name: String,
    pub kind: ShellKind,
}
impl Shell {
    pub fn function(&self) -> String {
        let what = match self.kind {
            ShellKind::TexelBuffer(_) => "texel",
            ShellKind::InputAttachment(..) => "subpass",
            ShellKind::CompareAndSwap => "swap",
            ShellKind::PerVertex(_) => "vertex",
            ShellKind::Barycentric => "barycentric",
            ShellKind::BeginInterlock => "begin_interlock",
            ShellKind::EndInterlock => "end_interlock",
        };
        format!("cal3ds_{what}_{}", self.name)
    }
    /// It has to return something, for naga to take it.
    pub fn glsl(&self) -> String {
        let name = self.function();
        match self.kind {
            ShellKind::TexelBuffer(_) | ShellKind::PerVertex(_) => {
                format!("vec4 {name}(int at) {{ return vec4(0.0); }}\n")
            }
            ShellKind::InputAttachment(..) => format!("vec4 {name}() {{ return vec4(0.0); }}\n"),
            ShellKind::CompareAndSwap => {
                format!("uint {name}(ivec2 at, uint expected, uint value) {{ return 0u; }}\n")
            }
            ShellKind::Barycentric => format!("vec3 {name}() {{ return vec3(0.0); }}\n"),
            ShellKind::BeginInterlock | ShellKind::EndInterlock => format!("void {name}() {{}}\n"),
        }
    }
}

/// Numbers of the SPIR-V specification.
mod op {
    pub const NAME: u32 = 5;
    pub const EXTENSION: u32 = 10;
    pub const MEMORY_MODEL: u32 = 14;
    pub const ENTRY_POINT: u32 = 15;
    pub const EXECUTION_MODE: u32 = 16;
    pub const CAPABILITY: u32 = 17;
    pub const TYPE_INT: u32 = 21;
    pub const TYPE_FLOAT: u32 = 22;
    pub const TYPE_VECTOR: u32 = 23;
    pub const TYPE_IMAGE: u32 = 25;
    pub const TYPE_SAMPLER: u32 = 26;
    pub const TYPE_ARRAY: u32 = 28;
    pub const TYPE_POINTER: u32 = 32;
    pub const CONSTANT: u32 = 43;
    pub const CONSTANT_COMPOSITE: u32 = 44;
    pub const FUNCTION: u32 = 54;
    pub const FUNCTION_PARAMETER: u32 = 55;
    pub const FUNCTION_END: u32 = 56;
    pub const FUNCTION_CALL: u32 = 57;
    pub const VARIABLE: u32 = 59;
    pub const IMAGE_TEXEL_POINTER: u32 = 60;
    pub const LOAD: u32 = 61;
    pub const ACCESS_CHAIN: u32 = 65;
    pub const DECORATE: u32 = 71;
    pub const IMAGE_FETCH: u32 = 95;
    pub const IMAGE_READ: u32 = 98;
    pub const ATOMIC_COMPARE_EXCHANGE: u32 = 230;
    pub const LABEL: u32 = 248;
    pub const RETURN: u32 = 253;
    pub const RETURN_VALUE: u32 = 254;
    pub const BEGIN_INTERLOCK: u32 = 5364;
    pub const END_INTERLOCK: u32 = 5365;
}
mod storage {
    pub const UNIFORM_CONSTANT: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const IMAGE: u32 = 11;
}

/// The code and its operands, without the word that has the length.
type Instruction = Vec<u32>;
/// Sections of a module, in the order they come.
#[derive(Default)]
struct Sections {
    capabilities: Vec<Instruction>,
    extensions: Vec<Instruction>,
    /// Imports and the memory model.
    model: Vec<Instruction>,
    entry: Vec<Instruction>,
    modes: Vec<Instruction>,
    decorations: Vec<Instruction>,
    /// Types, constants and variables.
    globals: Vec<Instruction>,
    functions: Vec<Instruction>,
    names: HashMap<String, u32>,
    bound: u32,
}

/// Gives the shells their bodies, mends calls, and takes the names out, which only served to find them.
pub(super) fn fill_shells(words: Vec<u32>, shells: &[Shell]) -> Result<Vec<u32>, String> {
    let mut module = Sections::read(&words)?;
    module.pass_elements();
    for shell in shells {
        module.fill(shell)?;
    }
    Ok(module.write(&words[..5]))
}

fn text(words: &[u32]) -> String {
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).take_while(|byte| *byte != 0).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}
fn text_words(text: &str) -> Vec<u32> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.resize((bytes.len() / 4 + 1) * 4, 0);
    bytes.as_chunks().0.iter().map(|word| u32::from_le_bytes(*word)).collect()
}

impl Sections {
    fn read(words: &[u32]) -> Result<Self, String> {
        const BROKEN: &str = "SPIR-V with an instruction of no length";
        let mut module = Self { bound: *words.get(3).ok_or(BROKEN)?, ..Self::default() };
        let mut rest = &words[5..];
        while let [first, ..] = *rest {
            let length = (first >> 16) as usize;
            let (instruction, after) = rest.split_at_checked(length).filter(|_| length != 0).ok_or(BROKEN)?;
            rest = after;
            let mut instruction = instruction.to_vec();
            instruction[0] = first & 0xFFFF;
            let section = match instruction[0] {
                _ if !module.functions.is_empty() => &mut module.functions,
                op::FUNCTION => &mut module.functions,
                op::CAPABILITY => &mut module.capabilities,
                op::EXTENSION => &mut module.extensions,
                11 | op::MEMORY_MODEL => &mut module.model,
                op::ENTRY_POINT => &mut module.entry,
                op::EXECUTION_MODE | 331 => &mut module.modes,
                op::NAME => {
                    module.names.insert(text(&instruction[2..]), instruction[1]);
                    continue;
                }
                // Names of members, sources and the like.
                2..=8 | 330 => continue,
                71..=75 | 332 | 5632 | 5633 => &mut module.decorations,
                _ => &mut module.globals,
            };
            section.push(instruction);
        }
        Ok(module)
    }
    fn write(self, header: &[u32]) -> Vec<u32> {
        let mut words = header.to_vec();
        words[3] = self.bound;
        let sections = [
            self.capabilities,
            self.extensions,
            self.model,
            self.entry,
            self.modes,
            self.decorations,
            self.globals,
            self.functions,
        ];
        for mut instruction in sections.into_iter().flatten() {
            instruction[0] |= (instruction.len() as u32) << 16;
            words.append(&mut instruction);
        }
        words
    }

    fn id(&mut self) -> u32 {
        self.bound += 1;
        self.bound - 1
    }
    /// There may be no two of the same type.
    fn global(&mut self, instruction: Instruction, result_at: usize) -> u32 {
        let same = |other: &&Instruction| {
            other.len() == instruction.len()
                && other.iter().zip(&instruction).enumerate().all(|(at, (a, b))| at == result_at || a == b)
        };
        if let Some(found) = self.globals.iter().find(same) {
            return found[result_at];
        }
        let id = self.id();
        let mut instruction = instruction;
        instruction[result_at] = id;
        self.globals.push(instruction);
        id
    }
    fn ty(&mut self, code: u32, operands: &[u32]) -> u32 {
        self.global([&[code, 0], operands].concat(), 1)
    }
    fn vector(&mut self, component: u32, count: u32) -> u32 {
        self.ty(op::TYPE_VECTOR, &[component, count])
    }
    fn pointer(&mut self, class: u32, to: u32) -> u32 {
        self.ty(op::TYPE_POINTER, &[class, to])
    }
    fn uint(&mut self, value: u32) -> u32 {
        let ty = self.ty(op::TYPE_INT, &[32, 0]);
        self.global(vec![op::CONSTANT, ty, 0, value], 2)
    }
    /// A new one each time.
    fn variable(&mut self, class: u32, ty: u32, decorations: &[&[u32]]) -> u32 {
        let pointer = self.pointer(class, ty);
        let id = self.id();
        self.globals.push(vec![op::VARIABLE, pointer, id, class]);
        self.decorations.extend(decorations.iter().map(|decoration| [&[op::DECORATE, id], *decoration].concat()));
        if class == storage::INPUT {
            for entry in &mut self.entry {
                entry.push(id);
            }
        }
        id
    }
    fn image(&mut self, dimension: u32, sampled: u32, Place { set, binding }: Place, index: Option<u32>) -> [u32; 2] {
        let float = self.ty(op::TYPE_FLOAT, &[32]);
        let ty = self.ty(op::TYPE_IMAGE, &[float, dimension, 0, 0, 0, sampled, 0]);
        let mut decorations: Vec<&[u32]> = Vec::new();
        let (set, binding, index) = ([34, set], [33, binding], index.map(|index| [43, index]));
        decorations.extend([&set[..], &binding]);
        decorations.extend(index.as_ref().map(|index| &index[..]));
        [ty, self.variable(storage::UNIFORM_CONSTANT, ty, &decorations)]
    }
    fn needs(&mut self, capability: u32, extension: Option<&str>) {
        let capability = vec![op::CAPABILITY, capability];
        if !self.capabilities.contains(&capability) {
            self.capabilities.push(capability);
        }
        if let Some(extension) = extension {
            let extension = [vec![op::EXTENSION], text_words(extension)].concat();
            if !self.extensions.contains(&extension) {
                self.extensions.push(extension);
            }
        }
    }

    /// Functions take textures and samplers by pointer. naga loads an element of an array of them all the same.
    fn pass_elements(&mut self) {
        let opaque = |ty: u32| {
            let is_it =
                |global: &&Instruction| matches!(global[0], op::TYPE_IMAGE | op::TYPE_SAMPLER) && global[1] == ty;
            self.globals.iter().any(|global| is_it(&global))
        };
        let loads = self.functions.iter().filter(|code| code[0] == op::LOAD && opaque(code[1]));
        let pointers: HashMap<u32, u32> = loads.map(|load| (load[2], load[3])).collect();
        for call in self.functions.iter_mut().filter(|code| code[0] == op::FUNCTION_CALL) {
            for argument in &mut call[4..] {
                *argument = pointers.get(argument).copied().unwrap_or(*argument);
            }
        }
    }

    fn fill(&mut self, shell: &Shell) -> Result<(), String> {
        let missing = || format!("{} is not in the SPIR-V", shell.function());
        let id = *self.names.get(&shell.function()).ok_or_else(missing)?;
        let is_it = |instruction: &Instruction| instruction[0] == op::FUNCTION && instruction[2] == id;
        let start = self.functions.iter().position(is_it).ok_or_else(missing)?;
        let returned = self.functions[start][1];
        let parameters: Vec<u32> = self.functions[start + 1..]
            .iter()
            .take_while(|instruction| instruction[0] == op::FUNCTION_PARAMETER)
            .map(|instruction| instruction[2])
            .collect();
        let body = start + 1 + parameters.len();
        let end = self.functions[body..].iter().position(|instruction| instruction[0] == op::FUNCTION_END);
        let end = body + end.ok_or_else(missing)?;

        let result = self.id();
        let mut code = vec![vec![op::LABEL, self.id()]];
        match (shell.kind, &parameters[..]) {
            (ShellKind::TexelBuffer(place), &[at]) => {
                self.needs(46, None);
                let [ty, variable] = self.image(5, 1, place, None);
                let image = self.id();
                code.push(vec![op::LOAD, ty, image, variable]);
                code.push(vec![op::IMAGE_FETCH, returned, result, image, at]);
            }
            (ShellKind::InputAttachment(place, index), []) => {
                self.needs(40, None);
                let [ty, variable] = self.image(6, 2, place, Some(index));
                let int = self.ty(op::TYPE_INT, &[32, 1]);
                let zero = self.global(vec![op::CONSTANT, int, 0, 0], 2);
                let pair = self.vector(int, 2);
                let here = self.global(vec![op::CONSTANT_COMPOSITE, pair, 0, zero, zero], 2);
                let image = self.id();
                code.push(vec![op::LOAD, ty, image, variable]);
                code.push(vec![op::IMAGE_READ, returned, result, image, here]);
            }
            (ShellKind::CompareAndSwap, &[at, expected, value]) => {
                let image = *self.names.get(&shell.name).ok_or_else(|| format!("{} is no image", shell.name))?;
                let pointer = self.pointer(storage::IMAGE, returned);
                let [none, device] = [0, 1].map(|value| self.uint(value));
                let texel = self.id();
                code.push(vec![op::IMAGE_TEXEL_POINTER, pointer, texel, image, at, none]);
                let operands = [returned, result, texel, device, none, none, value, expected];
                code.push([&[op::ATOMIC_COMPARE_EXCHANGE], &operands[..]].concat());
            }
            (ShellKind::PerVertex(location), &[vertex]) => {
                self.needs(5284, Some("SPV_KHR_fragment_shader_barycentric"));
                let three = self.uint(3);
                let array = self.ty(op::TYPE_ARRAY, &[returned, three]);
                let variable = self.variable(storage::INPUT, array, &[&[30, location], &[5285]]);
                let pointer = self.pointer(storage::INPUT, returned);
                let element = self.id();
                code.push(vec![op::ACCESS_CHAIN, pointer, element, variable, vertex]);
                code.push(vec![op::LOAD, returned, result, element]);
            }
            (ShellKind::Barycentric, []) => {
                self.needs(5284, Some("SPV_KHR_fragment_shader_barycentric"));
                let variable = self.variable(storage::INPUT, returned, &[&[11, 5286]]);
                code.push(vec![op::LOAD, returned, result, variable]);
            }
            (ShellKind::BeginInterlock | ShellKind::EndInterlock, []) => {
                self.needs(5378, Some("SPV_EXT_fragment_shader_interlock"));
                // Per pixel and in order, as GLSL has it if a shader does not say.
                let mode = vec![op::EXECUTION_MODE, self.entry[0][2], 5366];
                if !self.modes.contains(&mode) {
                    self.modes.push(mode);
                }
                let begins = shell.kind == ShellKind::BeginInterlock;
                code.push(vec![if begins { op::BEGIN_INTERLOCK } else { op::END_INTERLOCK }]);
            }
            _ => return Err(format!("{} has other parameters", shell.function())),
        }
        let is_void = matches!(shell.kind, ShellKind::BeginInterlock | ShellKind::EndInterlock);
        code.push(if is_void { vec![op::RETURN] } else { vec![op::RETURN_VALUE, result] });
        self.functions.splice(body..end, code);
        Ok(())
    }
}
