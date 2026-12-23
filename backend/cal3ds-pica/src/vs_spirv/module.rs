// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: a SPIR-V module being written.
//!
//! `rspirv` returns an error where an instruction is outside of a block. Here that is a fault of the generator, so it
//! panics.

use rspirv::binary::Assemble;
use rspirv::dr::{Builder, InsertPoint, Instruction, Operand};
use rspirv::spirv::{
    AddressingModel, BuiltIn, Capability, Decoration, ExecutionMode, ExecutionModel, FunctionControl, GlslStd450Op,
    LoopControl, MemoryModel, Op, SelectionControl, StorageClass,
};
use std::collections::HashMap;

pub type Id = u32;

const IN_BLOCK: &str = "inside of a block";

pub struct Module {
    b: Builder,
    /// Types and constants. Each may be declared only once.
    globals: HashMap<(Op, Option<Id>, Vec<Operand>), Id>,
    /// Inputs and outputs of the entry point.
    interface: Vec<Id>,
    glsl: Id,
    pub types: Types,
}
#[derive(Clone, Copy, Default)]
pub struct Types {
    pub void: Id,
    pub bool: Id,
    pub f32: Id,
    pub i32: Id,
    pub u32: Id,
    pub vec2: Id,
    pub vec3: Id,
    pub vec4: Id,
    pub ivec3: Id,
    pub ivec4: Id,
    pub uvec4: Id,
    pub bvec2: Id,
    pub bvec4: Id,
}

impl Module {
    pub fn new() -> Self {
        let mut b = Builder::new();
        b.set_version(1, 3);
        b.memory_model(AddressingModel::Logical, MemoryModel::GLSL450);
        let glsl = b.ext_inst_import("GLSL.std.450");
        let mut m = Self { b, globals: HashMap::new(), interface: Vec::new(), glsl, types: Types::default() };
        let bits = Operand::LiteralBit32;
        let void = m.global(Op::TypeVoid, None, vec![]);
        let bool = m.global(Op::TypeBool, None, vec![]);
        let f32 = m.global(Op::TypeFloat, None, vec![bits(32)]);
        let i32 = m.global(Op::TypeInt, None, vec![bits(32), bits(1)]);
        let u32 = m.global(Op::TypeInt, None, vec![bits(32), bits(0)]);
        let mut vector = |of, len| m.global(Op::TypeVector, None, vec![Operand::IdRef(of), bits(len)]);
        m.types = Types {
            void,
            bool,
            f32,
            i32,
            u32,
            vec2: vector(f32, 2),
            vec3: vector(f32, 3),
            vec4: vector(f32, 4),
            ivec3: vector(i32, 3),
            ivec4: vector(i32, 4),
            uvec4: vector(u32, 4),
            bvec2: vector(bool, 2),
            bvec4: vector(bool, 4),
        };
        m
    }
    pub fn finish(mut self, stage: ExecutionModel, main: Id) -> Vec<u32> {
        self.b.entry_point(stage, main, "main", &self.interface);
        self.b.module().assemble()
    }
    pub fn capability(&mut self, capability: Capability) {
        self.b.capability(capability);
    }
    pub fn execution_mode(&mut self, main: Id, mode: ExecutionMode, params: &[u32]) {
        self.b.execution_mode(main, mode, params);
    }

    // Types and constants.

    fn global(&mut self, op: Op, ty: Option<Id>, operands: Vec<Operand>) -> Id {
        let b = &mut self.b;
        *self.globals.entry((op, ty, operands)).or_insert_with_key(|(op, ty, operands)| {
            let id = b.id();
            b.insert_types_global_values(InsertPoint::End, Instruction::new(*op, *ty, Some(id), operands.clone()));
            id
        })
    }
    pub fn pointer(&mut self, storage: StorageClass, to: Id) -> Id {
        self.global(Op::TypePointer, None, vec![Operand::StorageClass(storage), Operand::IdRef(to)])
    }
    /// `len` is a constant.
    pub fn array(&mut self, of: Id, len: Id) -> Id {
        self.global(Op::TypeArray, None, vec![Operand::IdRef(of), Operand::IdRef(len)])
    }
    /// For a uniform block, where the elements have a distance.
    pub fn uniform_array(&mut self, of: Id, len: u32) -> Id {
        let len = self.u32(len);
        let array = self.array(of, len);
        self.decorate(array, Decoration::ArrayStride, &[16]);
        array
    }
    /// A block of uniforms in set 0. Members are type and offset.
    pub fn uniform_block(&mut self, binding: u32, members: &[(Id, u32)]) -> Id {
        let ty = self.b.type_struct(members.iter().map(|member| member.0));
        for (n, &(_, offset)) in members.iter().enumerate() {
            self.b.member_decorate(ty, n as u32, Decoration::Offset, [Operand::LiteralBit32(offset)]);
        }
        self.decorate(ty, Decoration::Block, &[]);
        let block = self.global_variable(StorageClass::Uniform, ty);
        self.decorate(block, Decoration::DescriptorSet, &[0]);
        self.decorate(block, Decoration::Binding, &[binding]);
        block
    }
    /// `gl_PerVertex` with the position, which is invariant, and maybe two clip distances.
    pub fn per_vertex(&mut self, clip_planes: bool) -> Id {
        let mut members = vec![self.types.vec4];
        if clip_planes {
            self.capability(Capability::ClipDistance);
            let two = self.u32(2);
            members.push(self.array(self.types.f32, two));
        }
        let ty = self.b.type_struct(members);
        let builtin = |builtin| [Operand::BuiltIn(builtin)];
        self.b.member_decorate(ty, 0, Decoration::Invariant, []);
        self.b.member_decorate(ty, 0, Decoration::BuiltIn, builtin(BuiltIn::Position));
        if clip_planes {
            self.b.member_decorate(ty, 1, Decoration::BuiltIn, builtin(BuiltIn::ClipDistance));
        }
        self.decorate(ty, Decoration::Block, &[]);
        let variable = self.global_variable(StorageClass::Output, ty);
        self.interface.push(variable);
        variable
    }
    fn decorate(&mut self, id: Id, decoration: Decoration, params: &[u32]) {
        self.b.decorate(id, decoration, params.iter().map(|&param| Operand::LiteralBit32(param)));
    }
    pub fn global_variable(&mut self, storage: StorageClass, ty: Id) -> Id {
        let (pointer, id) = (self.pointer(storage, ty), self.b.id());
        let variable = Instruction::new(Op::Variable, Some(pointer), Some(id), vec![Operand::StorageClass(storage)]);
        self.b.insert_types_global_values(InsertPoint::End, variable);
        id
    }
    pub fn interface_variable(&mut self, storage: StorageClass, ty: Id, location: u32) -> Id {
        let variable = self.global_variable(storage, ty);
        self.decorate(variable, Decoration::Location, &[location]);
        self.interface.push(variable);
        variable
    }
    fn constant(&mut self, ty: Id, bits: u32) -> Id {
        self.global(Op::Constant, Some(ty), vec![Operand::LiteralBit32(bits)])
    }
    pub fn f32(&mut self, value: f32) -> Id {
        self.constant(self.types.f32, value.to_bits())
    }
    pub fn i32(&mut self, value: i32) -> Id {
        self.constant(self.types.i32, value as u32)
    }
    pub fn u32(&mut self, value: u32) -> Id {
        self.constant(self.types.u32, value)
    }
    pub fn bool(&mut self, value: bool) -> Id {
        self.global(if value { Op::ConstantTrue } else { Op::ConstantFalse }, Some(self.types.bool), vec![])
    }
    /// A constant vector or array.
    pub fn constants(&mut self, ty: Id, parts: &[Id]) -> Id {
        self.global(Op::ConstantComposite, Some(ty), parts.iter().map(|&part| Operand::IdRef(part)).collect())
    }
    pub fn vec4(&mut self, value: [f32; 4]) -> Id {
        let parts = value.map(|x| self.f32(x));
        self.constants(self.types.vec4, &parts)
    }

    // Functions and blocks.

    /// With its first block open. Returns the function and its parameters.
    pub fn begin_function(&mut self, returns: Id, params: &[Id]) -> (Id, Vec<Id>) {
        let signature = [returns].iter().chain(params).map(|&ty| Operand::IdRef(ty)).collect();
        let ty = self.global(Op::TypeFunction, None, signature);
        let function = self.b.begin_function(returns, None, FunctionControl::NONE, ty).expect("not in a function");
        let params = params.iter().map(|&ty| self.b.function_parameter(ty).expect("in a function")).collect();
        let entry = self.label();
        self.begin(entry);
        (function, params)
    }
    pub fn end_function(&mut self) {
        self.b.end_function().expect("in a function");
    }
    /// Only at the start of a function's first block.
    pub fn local_variable(&mut self, ty: Id) -> Id {
        let pointer = self.pointer(StorageClass::Function, ty);
        self.b.variable(pointer, None, StorageClass::Function, None)
    }
    pub fn label(&mut self) -> Id {
        self.b.id()
    }
    pub fn begin(&mut self, label: Id) {
        self.b.begin_block(Some(label)).expect("the last block has ended");
    }
    /// Whether a block is open, so that what follows can still run.
    pub fn is_open(&self) -> bool {
        self.b.selected_block().is_some()
    }
    pub fn branch(&mut self, to: Id) {
        self.b.branch(to).expect(IN_BLOCK);
    }
    /// A selection whose branches meet at `merge`.
    pub fn branch_if(&mut self, condition: Id, then: Id, or: Id, merge: Id) {
        self.b.selection_merge(merge, SelectionControl::NONE).expect(IN_BLOCK);
        self.b.branch_conditional(condition, then, or, []).expect(IN_BLOCK);
    }
    /// The way into or out of a loop, whose merge is declared in its header.
    pub fn branch_in_loop(&mut self, condition: Id, then: Id, or: Id) {
        self.b.branch_conditional(condition, then, or, []).expect(IN_BLOCK);
    }
    pub fn loop_merge(&mut self, merge: Id, next: Id) {
        self.b.loop_merge(merge, next, LoopControl::NONE, []).expect(IN_BLOCK);
    }
    pub fn switch(&mut self, value: Id, default: Id, cases: &[(u32, Id)], merge: Id) {
        self.b.selection_merge(merge, SelectionControl::NONE).expect(IN_BLOCK);
        let cases = cases.iter().map(|&(value, label)| (Operand::LiteralBit32(value), label));
        self.b.switch(value, default, cases).expect(IN_BLOCK);
    }
    pub fn ret(&mut self) {
        self.b.ret().expect(IN_BLOCK);
    }
    pub fn ret_value(&mut self, value: Id) {
        self.b.ret_value(value).expect(IN_BLOCK);
    }
    pub fn unreachable(&mut self) {
        self.b.unreachable().expect(IN_BLOCK);
    }

    // Instructions.

    fn insert(&mut self, op: Op, ty: Option<Id>, operands: Vec<Operand>) -> Id {
        let id = ty.map(|_| self.b.id());
        self.b.insert_into_block(InsertPoint::End, Instruction::new(op, ty, id, operands)).expect(IN_BLOCK);
        id.unwrap_or_default()
    }
    /// An instruction whose operands are all values.
    pub fn op(&mut self, op: Op, ty: Id, operands: &[Id]) -> Id {
        self.insert(op, Some(ty), ids(operands))
    }
    /// The same for one without a result.
    pub fn effect(&mut self, op: Op, operands: &[Id]) {
        self.insert(op, None, ids(operands));
    }
    pub fn glsl(&mut self, function: GlslStd450Op, ty: Id, operands: &[Id]) -> Id {
        let mut all = vec![Operand::IdRef(self.glsl), Operand::LiteralExtInstInteger(function as u32)];
        all.extend(ids(operands));
        self.insert(Op::ExtInst, Some(ty), all)
    }
    pub fn call(&mut self, returns: Id, function: Id, arguments: &[Id]) -> Id {
        let mut all = vec![function];
        all.extend(arguments);
        self.op(Op::FunctionCall, returns, &all)
    }
    pub fn load(&mut self, ty: Id, pointer: Id) -> Id {
        self.op(Op::Load, ty, &[pointer])
    }
    pub fn store(&mut self, pointer: Id, value: Id) {
        self.effect(Op::Store, &[pointer, value]);
    }
    /// Pointer to a part of type `ty`.
    pub fn chain(&mut self, storage: StorageClass, ty: Id, base: Id, path: &[Id]) -> Id {
        let pointer = self.pointer(storage, ty);
        let mut all = vec![base];
        all.extend(path);
        self.op(Op::AccessChain, pointer, &all)
    }
    /// Component of a vector of floats.
    pub fn component(&mut self, vector: Id, n: u32) -> Id {
        self.component_of(self.types.f32, vector, n)
    }
    pub fn component_of(&mut self, ty: Id, vector: Id, n: u32) -> Id {
        self.insert(Op::CompositeExtract, Some(ty), vec![Operand::IdRef(vector), Operand::LiteralBit32(n)])
    }
    pub fn components<const N: usize>(&mut self, vector: Id) -> [Id; N] {
        std::array::from_fn(|n| self.component(vector, n as u32))
    }
    /// A `vec4` with one component exchanged.
    pub fn with(&mut self, vector: Id, n: u32, value: Id) -> Id {
        let operands = vec![Operand::IdRef(value), Operand::IdRef(vector), Operand::LiteralBit32(n)];
        self.insert(Op::CompositeInsert, Some(self.types.vec4), operands)
    }
    pub fn shuffle(&mut self, ty: Id, a: Id, b: Id, from: &[u32]) -> Id {
        let mut operands = ids(&[a, b]);
        operands.extend(from.iter().map(|&n| Operand::LiteralBit32(n)));
        self.insert(Op::VectorShuffle, Some(ty), operands)
    }
    /// A vector of four with one value everywhere.
    pub fn splat(&mut self, ty: Id, value: Id) -> Id {
        self.op(Op::CompositeConstruct, ty, &[value; 4])
    }
}
fn ids(ids: &[Id]) -> Vec<Operand> {
    ids.iter().map(|&id| Operand::IdRef(id)).collect()
}
