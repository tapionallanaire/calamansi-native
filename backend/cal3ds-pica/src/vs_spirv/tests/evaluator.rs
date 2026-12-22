// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: runs a SPIR-V module on the CPU, as far as the generators here use the language.
//!
//! What was never written is not a number, and types and layouts come from the module, so a store that is missing or an
//! offset that is wrong shows in the result.

use rspirv::dr::{Block, Function, Instruction, Module, Operand};
use rspirv::spirv::{BuiltIn, Capability, Decoration, ExecutionModel, GlslStd450Op as Glsl, Op, StorageClass};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    F(f32),
    /// Both signs.
    I(u32),
    B(bool),
    V(Vec<Value>),
    /// Variable and the way into it.
    Pointer(u32, Vec<usize>),
}
use Value::{B, F, I, V};

impl Value {
    pub fn floats(&self) -> Vec<f32> {
        match self {
            V(parts) => parts.iter().flat_map(Value::floats).collect(),
            F(value) => vec![*value],
            other => panic!("{other:?} is no float"),
        }
    }
    pub fn vector(values: &[f32]) -> Self {
        V(values.iter().map(|&x| F(x)).collect())
    }
    fn f(&self) -> f32 {
        let F(value) = self else { panic!("{self:?} is no float") };
        *value
    }
    fn i(&self) -> u32 {
        let I(value) = self else { panic!("{self:?} is no integer") };
        *value
    }
    fn b(&self) -> bool {
        let B(value) = self else { panic!("{self:?} is no bool") };
        *value
    }
    fn parts(&self) -> &[Value] {
        let V(parts) = self else { panic!("{self:?} has no parts") };
        parts
    }
}

/// What a vertex has after the stage: outputs by location, the position and the clip distances.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vertex {
    pub outputs: HashMap<u32, Vec<f32>>,
    pub position: Vec<f32>,
    pub clip: Vec<f32>,
}

pub struct Evaluator {
    module: Module,
    types: HashMap<u32, Instruction>,
    decorations: HashMap<(u32, Option<u32>, Decoration), Vec<u32>>,
    constants: HashMap<u32, Value>,
    /// Variable to type and storage class.
    variables: HashMap<u32, (u32, StorageClass)>,
    memory: HashMap<u32, Value>,
    emitted: Vec<Vertex>,
    steps: u32,
}

fn literal(operand: &Operand) -> u32 {
    match operand {
        Operand::LiteralBit32(value) | Operand::IdRef(value) | Operand::LiteralExtInstInteger(value) => *value,
        Operand::BuiltIn(value) => *value as u32,
        other => panic!("{other:?} is no word"),
    }
}
fn word(instruction: &Instruction, n: usize) -> u32 {
    literal(&instruction.operands[n])
}

impl Evaluator {
    pub fn new(words: &[u32]) -> Self {
        let module = rspirv::dr::load_words(words).unwrap();
        let mut new = Self {
            types: HashMap::new(),
            decorations: HashMap::new(),
            constants: HashMap::new(),
            variables: HashMap::new(),
            memory: HashMap::new(),
            emitted: Vec::new(),
            steps: 0,
            module,
        };
        for annotation in &new.module.annotations {
            let (member, at) = match annotation.class.opcode {
                Op::MemberDecorate => (Some(word(annotation, 1)), 2),
                _ => (None, 1),
            };
            let Operand::Decoration(decoration) = annotation.operands[at] else { panic!() };
            let values = annotation.operands[at + 1..].iter().map(literal).collect();
            let old = new.decorations.insert((word(annotation, 0), member, decoration), values);
            assert!(old.is_none(), "{decoration:?} twice");
        }
        for global in &new.module.types_global_values {
            let id = global.result_id.unwrap();
            let constant = match global.class.opcode {
                Op::Constant => match new.types[&global.result_type.unwrap()].class.opcode {
                    Op::TypeFloat => F(f32::from_bits(word(global, 0))),
                    _ => I(word(global, 0)),
                },
                Op::ConstantTrue => B(true),
                Op::ConstantFalse => B(false),
                Op::ConstantComposite => {
                    V(global.operands.iter().map(|part| new.constants[&literal(part)].clone()).collect())
                }
                Op::Variable => {
                    let Operand::StorageClass(storage) = global.operands[0] else { panic!() };
                    let pointee = word(&new.types[&global.result_type.unwrap()], 1);
                    new.variables.insert(id, (pointee, storage));
                    continue;
                }
                _ => {
                    new.types.insert(id, global.clone());
                    continue;
                }
            };
            new.constants.insert(id, constant);
        }
        new
    }
    pub fn module(&self) -> &Module {
        &self.module
    }
    fn decoration(&self, id: u32, member: Option<u32>, decoration: Decoration) -> Option<u32> {
        self.decorations.get(&(id, member, decoration)).map(|values| values.first().copied().unwrap_or(0))
    }
    pub fn is_vertex_shader(&self) -> bool {
        self.module.entry_points[0].operands[0] == Operand::ExecutionModel(ExecutionModel::Vertex)
    }
    pub fn has(&self, builtin: BuiltIn) -> bool {
        self.decorations.iter().any(|(key, values)| key.2 == Decoration::BuiltIn && values[..] == [builtin as u32])
    }
    pub fn capabilities(&self) -> Vec<Capability> {
        let of = |capability: &Instruction| match capability.operands[0] {
            Operand::Capability(capability) => capability,
            _ => panic!(),
        };
        self.module.capabilities.iter().map(of).collect()
    }
    /// Locations of the inputs or outputs.
    pub fn locations(&self, wanted: StorageClass) -> Vec<u32> {
        let of_class = self.variables.iter().filter(|(_, (_, storage))| *storage == wanted);
        let mut all: Vec<_> = of_class.filter_map(|(&id, _)| self.decoration(id, None, Decoration::Location)).collect();
        all.sort();
        all
    }

    fn parts_of(&self, ty: u32) -> Option<Vec<u32>> {
        let ty = &self.types[&ty];
        Some(match ty.class.opcode {
            Op::TypeVector => vec![word(ty, 0); word(ty, 1) as usize],
            Op::TypeArray => vec![word(ty, 0); self.constants[&word(ty, 1)].i() as usize],
            Op::TypeStruct => ty.operands.iter().map(literal).collect(),
            _ => return None,
        })
    }
    fn poison(&self, ty: u32) -> Value {
        match self.parts_of(ty) {
            Some(parts) => V(parts.into_iter().map(|part| self.poison(part)).collect()),
            None => match self.types[&ty].class.opcode {
                Op::TypeFloat => F(f32::NAN),
                Op::TypeBool => B(true),
                _ => I(0xDEAD_BEEF),
            },
        }
    }
    /// A uniform as the module sees these bytes.
    fn uniform(&self, ty: u32, bytes: &[u8]) -> Value {
        let Some(parts) = self.parts_of(ty) else {
            let bits = u32::from_le_bytes(bytes[..4].try_into().unwrap());
            return if self.types[&ty].class.opcode == Op::TypeFloat { F(f32::from_bits(bits)) } else { I(bits) };
        };
        let offset = |n: usize| match self.types[&ty].class.opcode {
            Op::TypeVector => n * 4,
            Op::TypeArray => n * self.decoration(ty, None, Decoration::ArrayStride).unwrap() as usize,
            _ => self.decoration(ty, Some(n as u32), Decoration::Offset).unwrap() as usize,
        };
        V(parts.iter().enumerate().map(|(n, &part)| self.uniform(part, &bytes[offset(n)..])).collect())
    }

    /// Runs the entry point. Inputs are by location, uniforms by binding. Returns the vertices that a geometry shader put
    /// out, or the one of a vertex shader.
    pub fn run(&mut self, inputs: &HashMap<u32, Value>, uniforms: [&[u8]; 2]) -> Vec<Vertex> {
        self.memory.clear();
        self.emitted.clear();
        self.steps = 0;
        for (&id, &(ty, storage)) in &self.variables {
            let value = match storage {
                StorageClass::Input => inputs[&self.decoration(id, None, Decoration::Location).unwrap()].clone(),
                StorageClass::Uniform => {
                    assert_eq!(self.decoration(id, None, Decoration::DescriptorSet), Some(0));
                    self.uniform(ty, uniforms[self.decoration(id, None, Decoration::Binding).unwrap() as usize])
                }
                _ => self.poison(ty),
            };
            self.memory.insert(id, value);
        }
        let main = word(&self.module.entry_points[0], 1);
        self.call(main, &[]);
        if self.emitted.is_empty() { vec![self.vertex()] } else { std::mem::take(&mut self.emitted) }
    }
    fn vertex(&self) -> Vertex {
        let mut vertex = Vertex::default();
        for (&id, &(ty, _)) in self.variables.iter().filter(|(_, (_, storage))| *storage == StorageClass::Output) {
            let value = &self.memory[&id];
            if let Some(location) = self.decoration(id, None, Decoration::Location) {
                vertex.outputs.insert(location, value.floats());
                continue;
            }
            for (n, part) in value.parts().iter().enumerate() {
                let builtin = self.decoration(ty, Some(n as u32), Decoration::BuiltIn).unwrap();
                if builtin == BuiltIn::Position as u32 {
                    vertex.position = part.floats();
                } else {
                    assert_eq!(builtin, BuiltIn::ClipDistance as u32);
                    vertex.clip = part.floats();
                }
            }
        }
        vertex
    }

    fn call(&mut self, id: u32, arguments: &[Value]) -> Option<Value> {
        let named = |function: &&Function| function.def.as_ref().unwrap().result_id == Some(id);
        let function = self.module.functions.iter().find(named).unwrap().clone();
        let mut values: HashMap<u32, Value> =
            function.parameters.iter().map(|p| p.result_id.unwrap()).zip(arguments.iter().cloned()).collect();
        let labels: HashMap<u32, &Block> =
            function.blocks.iter().map(|block| (block.label.as_ref().unwrap().result_id.unwrap(), block)).collect();
        let mut block = &function.blocks[0];
        'blocks: loop {
            for instruction in &block.instructions {
                self.steps += 1;
                assert!(self.steps < 2_000_000, "does not end");
                let value = |n: usize| {
                    let id = word(instruction, n);
                    if self.variables.contains_key(&id) {
                        return Value::Pointer(id, vec![]);
                    }
                    self.constants.get(&id).or_else(|| values.get(&id)).unwrap_or_else(|| panic!("%{id}")).clone()
                };
                match instruction.class.opcode {
                    Op::SelectionMerge | Op::LoopMerge => {}
                    Op::Branch => {
                        block = labels[&word(instruction, 0)];
                        continue 'blocks;
                    }
                    Op::BranchConditional => {
                        block = labels[&word(instruction, if value(0).b() { 1 } else { 2 })];
                        continue 'blocks;
                    }
                    Op::Switch => {
                        let wanted = value(0).i();
                        let case = instruction.operands[2..].chunks(2).find(|case| literal(&case[0]) == wanted);
                        block = labels[&case.map_or(word(instruction, 1), |case| literal(&case[1]))];
                        continue 'blocks;
                    }
                    Op::Return => return None,
                    Op::ReturnValue => return Some(value(0)),
                    Op::Unreachable => panic!("came to an unreachable place"),
                    Op::EmitVertex => self.emitted.push(self.vertex()),
                    Op::EndPrimitive => assert_eq!(self.emitted.len() % 3, 0),
                    Op::Store => {
                        let (Value::Pointer(id, path), new) = (value(0), value(1)) else { panic!() };
                        let mut at = self.memory.get_mut(&id).unwrap();
                        for n in path {
                            let V(parts) = at else { panic!() };
                            at = &mut parts[n];
                        }
                        assert_eq!(std::mem::discriminant(at), std::mem::discriminant(&new));
                        *at = new;
                    }
                    Op::Variable => {
                        let id = instruction.result_id.unwrap();
                        let ty = word(&self.types[&instruction.result_type.unwrap()], 1);
                        let start = self.poison(ty);
                        self.memory.insert(id, start);
                        values.insert(id, Value::Pointer(id, vec![]));
                    }
                    Op::FunctionCall => {
                        let arguments: Vec<_> = (1..instruction.operands.len()).map(value).collect();
                        if let Some(result) = self.call(word(instruction, 0), &arguments) {
                            values.insert(instruction.result_id.unwrap(), result);
                        }
                    }
                    _ => {
                        let result = self.compute(instruction, &value);
                        values.insert(instruction.result_id.unwrap(), result);
                    }
                }
            }
            panic!("a block without an end");
        }
    }

    fn compute(&self, instruction: &Instruction, value: &dyn Fn(usize) -> Value) -> Value {
        let ff = |f: fn(f32, f32) -> f32| each(&[value(0), value(1)], &|x| F(f(x[0].f(), x[1].f())));
        let fb = |f: fn(&f32, &f32) -> bool| each(&[value(0), value(1)], &|x| B(f(&x[0].f(), &x[1].f())));
        let ii = |f: fn(u32, u32) -> u32| I(f(value(0).i(), value(1).i()));
        let ib = |f: fn(u32, u32) -> bool| B(f(value(0).i(), value(1).i()));
        let bb = |f: fn(bool, bool) -> bool| B(f(value(0).b(), value(1).b()));
        match instruction.class.opcode {
            Op::Load => {
                let Value::Pointer(id, path) = value(0) else { panic!() };
                path.iter().fold(&self.memory[&id], |at, &n| &at.parts()[n]).clone()
            }
            Op::AccessChain => {
                let Value::Pointer(id, mut path) = value(0) else { panic!() };
                path.extend((1..instruction.operands.len()).map(|n| value(n).i() as usize));
                Value::Pointer(id, path)
            }
            Op::CompositeExtract => value(0).parts()[word(instruction, 1) as usize].clone(),
            Op::CompositeInsert => {
                let mut parts = value(1).parts().to_vec();
                parts[word(instruction, 2) as usize] = value(0);
                V(parts)
            }
            Op::CompositeConstruct => V((0..instruction.operands.len()).map(value).collect()),
            Op::VectorShuffle => {
                let all = [value(0).parts(), value(1).parts()].concat();
                V(instruction.operands[2..].iter().map(|n| all[literal(n) as usize].clone()).collect())
            }
            Op::VectorTimesScalar => each(&[value(0)], &|x| F(x[0].f() * value(1).f())),
            Op::FAdd => ff(|a, b| a + b),
            Op::FSub => ff(|a, b| a - b),
            Op::FMul => ff(|a, b| a * b),
            Op::FDiv => ff(|a, b| a / b),
            Op::FNegate => each(&[value(0)], &|x| F(-x[0].f())),
            Op::Dot => {
                let (a, b) = (value(0).floats(), value(1).floats());
                assert_eq!(a.len(), b.len());
                F(a.iter().zip(&b).fold(0.0, |sum, (a, b)| sum + a * b))
            }
            Op::IsNan => each(&[value(0)], &|x| B(x[0].f().is_nan())),
            Op::FOrdEqual => fb(f32::eq),
            Op::FUnordNotEqual => fb(f32::ne),
            Op::FOrdLessThan => fb(f32::lt),
            Op::FOrdLessThanEqual => fb(f32::le),
            Op::FOrdGreaterThan => fb(f32::gt),
            Op::FOrdGreaterThanEqual => fb(f32::ge),
            Op::Select => match value(0) {
                B(first) => value(if first { 1 } else { 2 }),
                all => each(&[all, value(1), value(2)], &|x| x[if x[0].b() { 1 } else { 2 }].clone()),
            },
            Op::LogicalAnd => bb(|a, b| a && b),
            Op::LogicalOr => bb(|a, b| a || b),
            Op::LogicalNot => B(!value(0).b()),
            Op::IAdd => ii(u32::wrapping_add),
            Op::ISub => ii(u32::wrapping_sub),
            Op::BitwiseAnd => ii(|a, b| a & b),
            Op::IEqual => ib(|a, b| a == b),
            Op::INotEqual => ib(|a, b| a != b),
            Op::ULessThanEqual => ib(|a, b| a <= b),
            Op::SLessThanEqual => ib(|a, b| a as i32 <= b as i32),
            Op::SGreaterThanEqual => ib(|a, b| a as i32 >= b as i32),
            Op::Bitcast => value(0),
            Op::ConvertFToS => I(value(0).f() as i32 as u32),
            Op::ConvertSToF => each(&[value(0)], &|x| F(x[0].i() as i32 as f32)),
            Op::ConvertUToF => each(&[value(0)], &|x| F(x[0].i() as f32)),
            Op::ExtInst => {
                let function = Glsl::from_u32(word(instruction, 1)).unwrap();
                let one = |f: fn(f32) -> f32| each(&[value(2)], &|x| F(f(x[0].f())));
                let two = |f: fn(f32, f32) -> f32| each(&[value(2), value(3)], &|x| F(f(x[0].f(), x[1].f())));
                match function {
                    Glsl::Floor => one(f32::floor),
                    Glsl::FAbs => one(f32::abs),
                    Glsl::Exp2 => one(f32::exp2),
                    Glsl::Log2 => one(f32::log2),
                    Glsl::InverseSqrt => one(|x| 1.0 / x.sqrt()),
                    Glsl::FMax => two(f32::max),
                    Glsl::FMin => two(f32::min),
                    Glsl::UMin => I(value(2).i().min(value(3).i())),
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }
}

/// On each component if the operands are vectors.
fn each(operands: &[Value], f: &dyn Fn(&[Value]) -> Value) -> Value {
    let V(first) = &operands[0] else { return f(operands) };
    V((0..first.len()).map(|n| f(&operands.iter().map(|o| o.parts()[n].clone()).collect::<Vec<_>>())).collect())
}
