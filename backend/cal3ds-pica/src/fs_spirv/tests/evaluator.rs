// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: runs a fragment shader on the CPU, as far as the generators here and in the C++ use the language.
//!
//! Inputs are found by location, uniforms by their offsets and textures by set and binding, all from the module. What was
//! never written is not a number. Results that are marked with relaxed precision are rounded to eleven bits, so a mark that
//! is missing or too much shows in the result.
//!
//! There are no neighbours here: a derivative is made up from its operand, which is enough to see whether two shaders do
//! the same with it.

use rspirv::dr::{Block, Function, Instruction, Module, Operand};
use rspirv::spirv::{BuiltIn, Decoration, GlslStd450Op as Glsl, Op, StorageClass};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    F(f32),
    /// Both signs.
    I(u32),
    B(bool),
    V(Vec<Value>),
    /// Variable and the way into it.
    Pointer(u32, Vec<usize>),
    /// Set and binding.
    Image(u32, u32),
}
use Value::{B, F, I, V};

impl Value {
    pub fn floats(&self) -> Vec<f32> {
        self.leaves().iter().map(Value::f).collect()
    }
    pub fn vector(values: &[f32]) -> Self {
        V(values.iter().map(|&x| F(x)).collect())
    }
    fn leaves(&self) -> Vec<Value> {
        match self {
            V(parts) => parts.iter().flat_map(Value::leaves).collect(),
            other => vec![other.clone()],
        }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Access {
    Fetch,
    ReadHere,
    Gather,
    Sample,
    SampleBiased,
    SampleLevel,
    SampleProjected,
}
/// One access to an image: kind, set, binding, and the bits of the coordinates and the level.
pub type Read = (Access, u32, u32, Vec<u32>);

/// What goes into a fragment shader.
pub struct Fragment<'a> {
    /// By location. An input of each corner is a vector of three.
    pub inputs: HashMap<u32, Value>,
    pub position: [f32; 4],
    pub barycentric: [f32; 3],
    pub uniforms: &'a [u8],
    /// Gives a texel. The integers of a shadow map are its bits.
    pub texel: &'a dyn Fn(&Read) -> [f32; 4],
}
/// What comes out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub is_killed: bool,
    pub color: Option<Vec<f32>>,
    pub depth: Option<f32>,
    /// Sorted.
    pub reads: Vec<Read>,
}

pub struct Evaluator {
    pub module: Module,
    types: HashMap<u32, Instruction>,
    decorations: HashMap<(u32, Option<u32>, Decoration), u32>,
    relaxed: HashSet<u32>,
    constants: HashMap<u32, Value>,
    /// Variable to type and storage class.
    variables: HashMap<u32, (u32, StorageClass)>,
    memory: HashMap<u32, Value>,
    reads: Vec<Read>,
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
/// Rounded to the eleven bits of a half float. Its range is not looked at.
fn half(value: f32) -> f32 {
    let split = value * 8193.0;
    let rounded = split - (split - value);
    if rounded.is_finite() { rounded } else { value }
}

/// How the entry point ends.
enum End {
    Killed,
    Returned(Option<Value>),
}

impl Evaluator {
    pub fn new(words: &[u32]) -> Self {
        let module = rspirv::dr::load_words(words).unwrap();
        let mut new = Self {
            types: HashMap::new(),
            decorations: HashMap::new(),
            relaxed: HashSet::new(),
            constants: HashMap::new(),
            variables: HashMap::new(),
            memory: HashMap::new(),
            reads: Vec::new(),
            module,
        };
        for annotation in &new.module.annotations {
            let (member, at) = match annotation.class.opcode {
                Op::MemberDecorate => (Some(word(annotation, 1)), 2),
                _ => (None, 1),
            };
            let Operand::Decoration(decoration) = annotation.operands[at] else { panic!() };
            if decoration == Decoration::RelaxedPrecision {
                assert!(new.relaxed.insert(word(annotation, 0)), "relaxed twice");
                continue;
            }
            let value = annotation.operands.get(at + 1).map_or(0, literal);
            let old = new.decorations.insert((word(annotation, 0), member, decoration), value);
            assert!(old.is_none(), "{decoration:?} twice");
        }
        for global in &new.module.types_global_values {
            let id = global.result_id.unwrap();
            let constant = match global.class.opcode {
                Op::Constant => match new.types[&global.result_type.unwrap()].class.opcode {
                    Op::TypeFloat => F(f32::from_bits(word(global, 0))),
                    _ => I(word(global, 0)),
                },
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
    fn decoration(&self, id: u32, member: Option<u32>, decoration: Decoration) -> Option<u32> {
        self.decorations.get(&(id, member, decoration)).copied()
    }
    pub fn relaxed_count(&self) -> usize {
        self.relaxed.len()
    }
    /// Locations of the inputs or outputs.
    pub fn locations(&self, wanted: StorageClass) -> Vec<u32> {
        let of_class = self.variables.iter().filter(|(_, (_, storage))| *storage == wanted);
        let mut all: Vec<_> = of_class.filter_map(|(&id, _)| self.decoration(id, None, Decoration::Location)).collect();
        all.sort();
        all
    }
    /// How many floats an input has.
    pub fn input_len(&self, location: u32) -> usize {
        let is_it = |id: &u32| {
            self.variables[id].1 == StorageClass::Input
                && self.decoration(*id, None, Decoration::Location) == Some(location)
        };
        let id = self.variables.keys().find(|id| is_it(id)).unwrap();
        self.poison(self.variables[id].0).leaves().len()
    }
    /// How often an instruction is in the module.
    pub fn count(&self, op: Op) -> usize {
        self.module.all_inst_iter().filter(|instruction| instruction.class.opcode == op).count()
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
                Op::TypeInt => I(0xDEAD_BEEF),
                other => panic!("{other:?} in memory"),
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

    pub fn run(&mut self, fragment: &Fragment) -> Outcome {
        self.memory.clear();
        self.reads.clear();
        for (&id, &(ty, storage)) in &self.variables {
            let place = |decoration| self.decoration(id, None, decoration);
            let descriptor = (place(Decoration::DescriptorSet), place(Decoration::Binding));
            let value = match storage {
                StorageClass::Input => match place(Decoration::BuiltIn).and_then(BuiltIn::from_u32) {
                    Some(BuiltIn::FragCoord) => Value::vector(&fragment.position),
                    Some(BuiltIn::BaryCoordKHR) => Value::vector(&fragment.barycentric),
                    Some(other) => panic!("{other:?}"),
                    None => fragment.inputs[&place(Decoration::Location).unwrap()].clone(),
                },
                StorageClass::Uniform => {
                    assert_eq!(descriptor, (Some(0), Some(2)));
                    self.uniform(ty, fragment.uniforms)
                }
                StorageClass::UniformConstant => Value::Image(descriptor.0.unwrap(), descriptor.1.unwrap()),
                _ => self.poison(ty),
            };
            if storage == StorageClass::Input {
                assert_eq!(value.leaves().len(), self.poison(ty).leaves().len(), "type of an input");
            }
            self.memory.insert(id, value);
        }
        let main = word(&self.module.entry_points[0], 1);
        let end = self.call(main, fragment);
        let mut outcome = Outcome { reads: std::mem::take(&mut self.reads), ..Outcome::default() };
        outcome.reads.sort();
        if let End::Killed = end {
            outcome.is_killed = true;
            return outcome;
        }
        for (&id, _) in self.variables.iter().filter(|(_, (_, storage))| *storage == StorageClass::Output) {
            let value = &self.memory[&id];
            match self.decoration(id, None, Decoration::Location) {
                Some(0) => outcome.color = Some(value.floats()),
                Some(other) => panic!("an output at {other}"),
                None => outcome.depth = Some(value.f()),
            }
        }
        outcome
    }

    fn call(&mut self, id: u32, fragment: &Fragment) -> End {
        let named = |function: &&Function| function.def.as_ref().unwrap().result_id == Some(id);
        let function = self.module.functions.iter().find(named).unwrap().clone();
        let mut values: HashMap<u32, Value> = HashMap::new();
        let label = |block: &Block| block.label.as_ref().unwrap().result_id.unwrap();
        let labels: HashMap<u32, &Block> = function.blocks.iter().map(|block| (label(block), block)).collect();
        let (mut block, mut from) = (&function.blocks[0], 0);
        'blocks: loop {
            for instruction in &block.instructions {
                let of = |id: u32| {
                    if self.variables.contains_key(&id) {
                        return Value::Pointer(id, vec![]);
                    }
                    self.constants.get(&id).or_else(|| values.get(&id)).unwrap_or_else(|| panic!("%{id}")).clone()
                };
                let value = |n: usize| of(word(instruction, n));
                let mut result = match instruction.class.opcode {
                    Op::SelectionMerge => continue,
                    Op::Branch | Op::BranchConditional => {
                        let way = match instruction.class.opcode {
                            Op::Branch => 0,
                            _ if value(0).b() => 1,
                            _ => 2,
                        };
                        from = label(block);
                        block = labels[&word(instruction, way)];
                        continue 'blocks;
                    }
                    Op::Kill => return End::Killed,
                    Op::Return => return End::Returned(None),
                    Op::ReturnValue => return End::Returned(Some(value(0))),
                    Op::Phi => {
                        let pair = instruction.operands.chunks(2).find(|pair| literal(&pair[1]) == from);
                        of(literal(&pair.expect("a value for this way")[0]))
                    }
                    Op::Store => {
                        let (Value::Pointer(id, path), new) = (value(0), value(1)) else { panic!() };
                        assert!(path.is_empty());
                        self.memory.insert(id, new);
                        continue;
                    }
                    Op::Variable => {
                        let id = instruction.result_id.unwrap();
                        let start = match instruction.operands.len() {
                            1 => self.poison(word(&self.types[&instruction.result_type.unwrap()], 1)),
                            _ => value(1),
                        };
                        self.memory.insert(id, start);
                        Value::Pointer(id, vec![])
                    }
                    Op::FunctionCall => match self.call(word(instruction, 0), fragment) {
                        End::Returned(Some(value)) => value,
                        _ => panic!("no value"),
                    },
                    Op::ImageFetch
                    | Op::ImageRead
                    | Op::ImageGather
                    | Op::ImageSampleImplicitLod
                    | Op::ImageSampleExplicitLod
                    | Op::ImageSampleProjImplicitLod => {
                        let read = self.read_of(instruction, &value);
                        let texel = (fragment.texel)(&read);
                        self.reads.push(read);
                        let element = word(&self.types[&instruction.result_type.unwrap()], 0);
                        let is_float = self.types[&element].class.opcode == Op::TypeFloat;
                        V(texel.map(|x| if is_float { F(x) } else { I(x.to_bits()) }).to_vec())
                    }
                    _ => self.compute(instruction, &value),
                };
                let id = instruction.result_id.unwrap();
                if self.relaxed.contains(&id) {
                    result = each(&[result], &|x| F(half(x[0].f())));
                }
                values.insert(id, result);
            }
            panic!("a block without an end");
        }
    }
    fn read_of(&self, instruction: &Instruction, value: &dyn Fn(usize) -> Value) -> Read {
        let Value::Image(set, binding) = value(0) else { panic!() };
        let mut at: Vec<u32> = value(1)
            .leaves()
            .iter()
            .map(|part| match part {
                F(value) => value.to_bits(),
                other => other.i(),
            })
            .collect();
        let last = |at: &mut Vec<u32>| at.push(value(3).f().to_bits());
        let access = match instruction.class.opcode {
            Op::ImageFetch => Access::Fetch,
            Op::ImageRead => Access::ReadHere,
            Op::ImageGather => {
                assert_eq!(value(2), I(0));
                Access::Gather
            }
            Op::ImageSampleProjImplicitLod => Access::SampleProjected,
            Op::ImageSampleImplicitLod if instruction.operands.len() == 2 => Access::Sample,
            Op::ImageSampleImplicitLod => {
                last(&mut at);
                Access::SampleBiased
            }
            _ => {
                last(&mut at);
                Access::SampleLevel
            }
        };
        (access, set, binding, at)
    }

    fn compute(&self, instruction: &Instruction, value: &dyn Fn(usize) -> Value) -> Value {
        let ff = |f: fn(f32, f32) -> f32| each(&[value(0), value(1)], &|x| F(f(x[0].f(), x[1].f())));
        let fb = |f: fn(&f32, &f32) -> bool| each(&[value(0), value(1)], &|x| B(f(&x[0].f(), &x[1].f())));
        let ii =
            |f: fn(i32, i32) -> i32| each(&[value(0), value(1)], &|x| I(f(x[0].i() as i32, x[1].i() as i32) as u32));
        let ib =
            |f: fn(&i32, &i32) -> bool| each(&[value(0), value(1)], &|x| B(f(&(x[0].i() as i32), &(x[1].i() as i32))));
        let bb = |f: fn(bool, bool) -> bool| each(&[value(0), value(1)], &|x| B(f(x[0].b(), x[1].b())));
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
            Op::Image => value(0),
            Op::CompositeExtract => {
                let path = (1..instruction.operands.len()).map(|n| word(instruction, n) as usize);
                path.fold(value(0), |at, n| at.parts()[n].clone())
            }
            Op::CompositeInsert => {
                let mut parts = value(1).parts().to_vec();
                parts[word(instruction, 2) as usize] = value(0);
                V(parts)
            }
            Op::CompositeConstruct => V((0..instruction.operands.len()).flat_map(|n| value(n).leaves()).collect()),
            Op::VectorShuffle => {
                let all = [value(0).parts(), value(1).parts()].concat();
                V(instruction.operands[2..].iter().map(|n| all[literal(n) as usize].clone()).collect())
            }
            Op::VectorTimesScalar => each(&[value(0)], &|x| F(x[0].f() * value(1).f())),
            Op::FAdd => ff(|a, b| a + b),
            Op::FSub => ff(|a, b| a - b),
            Op::FMul => ff(|a, b| a * b),
            Op::FDiv => ff(|a, b| a / b),
            Op::FMod => ff(|a, b| a - b * (a / b).floor()),
            Op::FNegate => each(&[value(0)], &|x| F(-x[0].f())),
            Op::Dot => F(dot(&value(0).floats(), &value(1).floats())),
            Op::DPdx => each(&[value(0)], &|x| F(x[0].f() * 0.375 + 0.01)),
            Op::DPdy => each(&[value(0)], &|x| F(0.02 - x[0].f() * 0.25)),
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
            Op::LogicalNot => each(&[value(0)], &|x| B(!x[0].b())),
            Op::Any => B(value(0).parts().iter().any(Value::b)),
            Op::All => B(value(0).parts().iter().all(Value::b)),
            Op::IAdd => ii(i32::wrapping_add),
            Op::ISub => ii(i32::wrapping_sub),
            Op::IMul => ii(i32::wrapping_mul),
            Op::SDiv => ii(i32::wrapping_div),
            // The sign of the second. None is negative.
            Op::SMod => ii(i32::rem_euclid),
            Op::BitwiseAnd => ii(|a, b| a & b),
            Op::BitwiseXor => ii(|a, b| a ^ b),
            Op::ShiftRightArithmetic => ii(|a, b| a >> b),
            Op::ShiftRightLogical => ii(|a, b| (a as u32 >> b) as i32),
            Op::IEqual => ib(i32::eq),
            Op::INotEqual => ib(i32::ne),
            Op::ULessThanEqual => ib(|&a, &b| a as u32 <= b as u32),
            Op::SLessThan => ib(i32::lt),
            Op::SLessThanEqual => ib(i32::le),
            Op::SGreaterThan => ib(i32::gt),
            Op::SGreaterThanEqual => ib(i32::ge),
            Op::Bitcast => value(0),
            Op::ConvertFToS => each(&[value(0)], &|x| I(x[0].f() as i32 as u32)),
            Op::ConvertSToF => each(&[value(0)], &|x| F(x[0].i() as i32 as f32)),
            Op::ConvertUToF => each(&[value(0)], &|x| F(x[0].i() as f32)),
            Op::ExtInst => {
                let one = |f: fn(f32) -> f32| each(&[value(2)], &|x| F(f(x[0].f())));
                let two = |f: fn(f32, f32) -> f32| each(&[value(2), value(3)], &|x| F(f(x[0].f(), x[1].f())));
                let three = |f: fn(f32, f32, f32) -> f32| {
                    each(&[value(2), value(3), value(4)], &|x| F(f(x[0].f(), x[1].f(), x[2].f())))
                };
                let length = || dot(&value(2).floats(), &value(2).floats()).sqrt();
                match Glsl::from_u32(word(instruction, 1)).unwrap() {
                    Glsl::Floor => one(f32::floor),
                    Glsl::Fract => one(|x| x - x.floor()),
                    Glsl::Round | Glsl::RoundEven => one(f32::round_ties_even),
                    Glsl::FAbs => one(f32::abs),
                    Glsl::FSign => one(|x| if x == 0.0 { 0.0 } else { x.signum() }),
                    Glsl::Sqrt => one(f32::sqrt),
                    Glsl::InverseSqrt => one(|x| 1.0 / x.sqrt()),
                    // The same on every host.
                    Glsl::Log2 => one(|x| f64::from(x).log2() as f32),
                    Glsl::FMax => two(f32::max),
                    Glsl::FMin => two(f32::min),
                    Glsl::FClamp => three(|x, low, high| x.max(low).min(high)),
                    Glsl::FMix => three(|a, b, t| a * (1.0 - t) + b * t),
                    Glsl::Fma => three(f32::mul_add),
                    Glsl::SMax => each(&[value(2), value(3)], &|x| I((x[0].i() as i32).max(x[1].i() as i32) as u32)),
                    Glsl::Length => F(length()),
                    Glsl::Normalize => each(&[value(2)], &|x| F(x[0].f() / length())),
                    Glsl::Cross => {
                        let (a, b) = (value(2).floats(), value(3).floats());
                        Value::vector(&[0, 1, 2].map(|n| {
                            let (i, j) = ((n + 1) % 3, (n + 2) % 3);
                            a[i] * b[j] - a[j] * b[i]
                        }))
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }
}
fn dot(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// On each component if the operands are vectors.
fn each(operands: &[Value], f: &dyn Fn(&[Value]) -> Value) -> Value {
    let V(first) = &operands[0] else { return f(operands) };
    V((0..first.len()).map(|n| f(&operands.iter().map(|o| o.parts()[n].clone()).collect::<Vec<_>>())).collect())
}
