// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: a fragment shader being written, as values that can be calculated with.
//!
//! `a * b + 0.5` writes the instructions for it. The type of a value is known, so it picks the instruction, and a number
//! takes the shape of the other side.
//!
//! `rspirv` returns an error where an instruction is outside of a block. Here that is a fault of the generator, so it
//! panics.

use rspirv::binary::Assemble;
use rspirv::dr::{Builder, InsertPoint, Instruction, Operand as Word};
use rspirv::spirv::{
    AddressingModel, BuiltIn, Capability, Decoration, Dim, ExecutionMode, ExecutionModel, FunctionControl,
    GlslStd450Op as Glsl, ImageFormat, ImageOperands, MemoryModel, Op, SelectionControl, StorageClass,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::{Add, Div, Mul, Neg, Sub};

pub type Id = u32;

const IN_BLOCK: &str = "inside of a block";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scalar {
    Bool,
    Float,
    Int,
    Uint,
}
/// A scalar or a vector of so many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ty(Scalar, u32);
impl Ty {
    pub const BOOL: Self = Self(Scalar::Bool, 1);
    pub const F32: Self = Self(Scalar::Float, 1);
    pub const VEC2: Self = Self(Scalar::Float, 2);
    pub const VEC3: Self = Self(Scalar::Float, 3);
    pub const VEC4: Self = Self(Scalar::Float, 4);
    pub const I32: Self = Self(Scalar::Int, 1);
    pub const IVEC4: Self = Self(Scalar::Int, 4);
    pub const U32: Self = Self(Scalar::Uint, 1);
    const fn of(self, scalar: Scalar) -> Self {
        Self(scalar, self.1)
    }
}

/// What is known of a value while the shader is made.
///
/// A rounded value holds in every component what rounding to 1/255 gives. That is so for the result of the rounding and
/// for what is made of it without arithmetic that could leave another value: picking components, clamping to 0 to 1 and
/// multiplying by a power of two. Rounding such a value again gives the same bits, at three instructions a component that
/// no driver can take out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Known {
    #[default]
    Nothing,
    Rounded,
    /// Every component is zero, and so rounded as well.
    Zero,
    /// Every component is one, and so rounded as well.
    One,
}

pub struct Module {
    b: RefCell<Builder>,
    /// Types and constants. Each may be declared only once.
    globals: RefCell<HashMap<(Op, Option<Id>, Vec<Word>), Id>>,
    /// Inputs and outputs of the entry point.
    interface: RefCell<Vec<Id>>,
    glsl: Id,
    /// While it is on, what the instructions that follow work out is marked as needing no more than half precision,
    /// where it is a float.
    relaxed: Cell<bool>,
}
/// A value in the shader.
#[derive(Clone, Copy)]
pub struct V<'m> {
    m: &'m Module,
    pub id: Id,
    ty: Ty,
    pub known: Known,
}
/// A variable in the shader, or a part of one.
#[derive(Clone, Copy)]
pub struct Var<'m> {
    m: &'m Module,
    id: Id,
    ty: Ty,
}
/// See [`Module::per_vertex_input`].
#[derive(Clone, Copy)]
pub struct PerVertex<'m> {
    m: &'m Module,
    id: Id,
    ty: Ty,
}
/// A texture or a table: a variable of a type that is no value.
#[derive(Clone, Copy)]
pub struct Image<'m> {
    m: &'m Module,
    id: Id,
    ty: Id,
    texel: Scalar,
}

impl Module {
    pub fn new() -> Self {
        let mut b = Builder::new();
        b.set_version(1, 3);
        b.memory_model(AddressingModel::Logical, MemoryModel::GLSL450);
        let glsl = b.ext_inst_import("GLSL.std.450");
        Self {
            b: b.into(),
            globals: Default::default(),
            interface: Default::default(),
            glsl,
            relaxed: Cell::new(false),
        }
    }
    pub fn finish(self, main: Id) -> Vec<u32> {
        let mut b = self.b.into_inner();
        b.entry_point(ExecutionModel::Fragment, main, "main", self.interface.into_inner());
        b.module().assemble()
    }
    pub fn capability(&self, capability: Capability) {
        self.b.borrow_mut().capability(capability);
    }
    pub fn extension(&self, name: &str) {
        self.b.borrow_mut().extension(name);
    }
    pub fn execution_mode(&self, main: Id, mode: ExecutionMode) {
        self.b.borrow_mut().execution_mode(main, mode, []);
    }

    // Types, constants and variables.

    fn global(&self, op: Op, ty: Option<Id>, operands: Vec<Word>) -> Id {
        *self
            .globals
            .borrow_mut()
            .entry((op, ty, operands))
            .or_insert_with_key(|(op, ty, operands)| self.new_global(*op, *ty, operands.clone()))
    }
    fn new_global(&self, op: Op, ty: Option<Id>, operands: Vec<Word>) -> Id {
        let mut b = self.b.borrow_mut();
        let id = b.id();
        b.insert_types_global_values(InsertPoint::End, Instruction::new(op, ty, Some(id), operands));
        id
    }
    fn type_id(&self, Ty(scalar, len): Ty) -> Id {
        let bits = Word::LiteralBit32;
        match (scalar, len) {
            (Scalar::Bool, 1) => self.global(Op::TypeBool, None, vec![]),
            (Scalar::Float, 1) => self.global(Op::TypeFloat, None, vec![bits(32)]),
            (Scalar::Int, 1) => self.global(Op::TypeInt, None, vec![bits(32), bits(1)]),
            (Scalar::Uint, 1) => self.global(Op::TypeInt, None, vec![bits(32), bits(0)]),
            _ => {
                let scalar = self.type_id(Ty(scalar, 1));
                self.global(Op::TypeVector, None, vec![Word::IdRef(scalar), bits(len)])
            }
        }
    }
    fn pointer(&self, storage: StorageClass, to: Id) -> Id {
        self.global(Op::TypePointer, None, vec![Word::StorageClass(storage), Word::IdRef(to)])
    }
    fn array(&self, of: Id, len: u32) -> Id {
        let len = self.constant(Ty::U32, len).id;
        self.global(Op::TypeArray, None, vec![Word::IdRef(of), Word::IdRef(len)])
    }
    fn constant(&self, ty: Ty, bits: u32) -> V<'_> {
        self.value(self.global(Op::Constant, Some(self.type_id(ty)), vec![Word::LiteralBit32(bits)]), ty)
    }
    pub fn f32(&self, value: f32) -> V<'_> {
        self.constant(Ty::F32, value.to_bits())
    }
    pub fn i32(&self, value: i32) -> V<'_> {
        self.constant(Ty::I32, value as u32)
    }
    fn constants(&self, scalar: Scalar, bits: &[u32]) -> V<'_> {
        let ty = Ty(scalar, bits.len() as u32);
        let parts = bits.iter().map(|&bits| Word::IdRef(self.constant(Ty(scalar, 1), bits).id)).collect();
        self.value(self.global(Op::ConstantComposite, Some(self.type_id(ty)), parts), ty)
    }
    pub fn vec<const N: usize>(&self, value: [f32; N]) -> V<'_> {
        self.constants(Scalar::Float, &value.map(f32::to_bits))
    }
    pub fn ivec2(&self, value: [i32; 2]) -> V<'_> {
        self.constants(Scalar::Int, &value.map(|v| v as u32))
    }
    /// The same number in each component.
    fn splat(&self, ty: Ty, bits: u32) -> V<'_> {
        match ty {
            Ty(_, 1) => self.constant(ty, bits),
            Ty(scalar, len) => self.constants(scalar, &[bits; 4][..len as usize]),
        }
    }
    pub fn filled(&self, ty: Ty, value: f32) -> V<'_> {
        self.splat(ty, value.to_bits())
    }
    fn value(&self, id: Id, ty: Ty) -> V<'_> {
        V { m: self, id, ty, known: Known::Nothing }
    }

    fn decorate(&self, id: Id, decoration: Decoration, params: &[u32]) {
        self.b.borrow_mut().decorate(id, decoration, params.iter().map(|&param| Word::LiteralBit32(param)));
    }
    fn global_variable(&self, storage: StorageClass, ty: Id) -> Id {
        let id = self.new_global(Op::Variable, Some(self.pointer(storage, ty)), vec![Word::StorageClass(storage)]);
        if matches!(storage, StorageClass::Input | StorageClass::Output) {
            self.interface.borrow_mut().push(id);
        }
        id
    }
    fn descriptor(&self, storage: StorageClass, ty: Id, set: u32, binding: u32) -> Id {
        let id = self.global_variable(storage, ty);
        self.decorate(id, Decoration::DescriptorSet, &[set]);
        self.decorate(id, Decoration::Binding, &[binding]);
        id
    }
    pub fn interface(&self, storage: StorageClass, ty: Ty, location: u32) -> Var<'_> {
        let id = self.global_variable(storage, self.type_id(ty));
        self.decorate(id, Decoration::Location, &[location]);
        Var { m: self, id, ty }
    }
    pub fn builtin(&self, storage: StorageClass, ty: Ty, builtin: BuiltIn) -> Var<'_> {
        let id = self.global_variable(storage, self.type_id(ty));
        self.b.borrow_mut().decorate(id, Decoration::BuiltIn, [Word::BuiltIn(builtin)]);
        Var { m: self, id, ty }
    }
    /// An input as each corner of the triangle has it.
    pub fn per_vertex_input(&self, ty: Ty, location: u32) -> PerVertex<'_> {
        let id = self.global_variable(StorageClass::Input, self.array(self.type_id(ty), 3));
        self.decorate(id, Decoration::Location, &[location]);
        self.decorate(id, Decoration::PerVertexKHR, &[]);
        PerVertex { m: self, id, ty }
    }
    /// The block of uniforms: `members` are type and offset, where a type may be an array or a struct.
    pub fn uniform_block(&self, set: u32, binding: u32, members: &[(Id, usize)]) -> Id {
        let ty = self.uniform_struct(members);
        self.decorate(ty, Decoration::Block, &[]);
        self.descriptor(StorageClass::Uniform, ty, set, binding)
    }
    pub fn uniform_struct(&self, members: &[(Id, usize)]) -> Id {
        let mut b = self.b.borrow_mut();
        let ty = b.type_struct(members.iter().map(|member| member.0));
        for (n, &(_, offset)) in members.iter().enumerate() {
            b.member_decorate(ty, n as u32, Decoration::Offset, [Word::LiteralBit32(offset as u32)]);
        }
        ty
    }
    /// Always a type of its own: an array with a stride must not also be the type of an input.
    pub fn uniform_array(&self, of: Id, len: usize, stride: usize) -> Id {
        let len = self.constant(Ty::U32, len as u32).id;
        let array = self.new_global(Op::TypeArray, None, ids(&[of, len]));
        self.decorate(array, Decoration::ArrayStride, &[stride as u32]);
        array
    }
    pub fn member_type(&self, ty: Ty) -> Id {
        self.type_id(ty)
    }
    pub fn uniform(&self, block: Id, ty: Ty, path: &[i32]) -> V<'_> {
        let mut operands = vec![block];
        operands.extend(path.iter().map(|&n| self.i32(n).id));
        let pointer = self.pointer(StorageClass::Uniform, self.type_id(ty));
        let id = self.op_id(Op::AccessChain, pointer, &operands);
        Var { m: self, id, ty }.load()
    }

    /// A table of texels behind a uniform texel buffer.
    pub fn table(&self, set: u32, binding: u32) -> Image<'_> {
        self.image(Scalar::Float, Dim::DimBuffer, false, set, binding)
    }
    /// A texture with its sampler.
    pub fn texture(&self, texel: Scalar, dim: Dim, set: u32, binding: u32) -> Image<'_> {
        self.image(texel, dim, true, set, binding)
    }
    /// The colour attachment of the pass, read where the fragment is.
    pub fn input_attachment(&self, set: u32, binding: u32) -> Image<'_> {
        self.capability(Capability::InputAttachment);
        let image = self.image(Scalar::Float, Dim::DimSubpassData, false, set, binding);
        self.decorate(image.id, Decoration::InputAttachmentIndex, &[0]);
        image
    }
    fn image(&self, texel: Scalar, dim: Dim, has_sampler: bool, set: u32, binding: u32) -> Image<'_> {
        let bits = Word::LiteralBit32;
        // 1 is for those that go with a sampler, tables among them, and 2 for those that do not.
        let sampled = if dim == Dim::DimSubpassData { 2 } else { 1 };
        let mut ty = self.global(
            Op::TypeImage,
            None,
            vec![
                Word::IdRef(self.type_id(Ty(texel, 1))),
                Word::Dim(dim),
                bits(0),
                bits(0),
                bits(0),
                bits(sampled),
                Word::ImageFormat(ImageFormat::Unknown),
            ],
        );
        if has_sampler {
            ty = self.global(Op::TypeSampledImage, None, vec![Word::IdRef(ty)]);
        }
        Image { m: self, id: self.descriptor(StorageClass::UniformConstant, ty, set, binding), ty, texel }
    }

    // Functions and blocks.

    /// A function without parameters, and with its first block open.
    pub fn begin_function(&self, returns: Option<Ty>) -> Id {
        let returns = returns.map_or_else(|| self.global(Op::TypeVoid, None, vec![]), |ty| self.type_id(ty));
        let ty = self.global(Op::TypeFunction, None, vec![Word::IdRef(returns)]);
        let mut b = self.b.borrow_mut();
        let function = b.begin_function(returns, None, FunctionControl::NONE, ty).expect("not in a function");
        b.begin_block(None).expect("the last block has ended");
        function
    }
    pub fn end_function(&self) {
        self.b.borrow_mut().end_function().expect("in a function");
    }
    /// A table in the function's memory, for an index that is not known. Only at the start of a function.
    pub fn local_table<'m, const N: usize>(&'m self, values: [i32; N]) -> impl Fn(V<'m>) -> V<'m> + use<'m, N> {
        let array = self.array(self.type_id(Ty::I32), N as u32);
        let pointer = self.pointer(StorageClass::Function, array);
        let parts = values.iter().map(|&value| Word::IdRef(self.i32(value).id)).collect();
        let values = self.global(Op::ConstantComposite, Some(array), parts);
        let table = self.b.borrow_mut().variable(pointer, None, StorageClass::Function, Some(values));
        move |index| {
            let pointer = self.pointer(StorageClass::Function, self.type_id(Ty::I32));
            Var { m: self, id: self.op_id(Op::AccessChain, pointer, &[table, index.id]), ty: Ty::I32 }.load()
        }
    }
    pub fn label(&self) -> Id {
        self.b.borrow_mut().id()
    }
    pub fn begin(&self, label: Id) {
        self.b.borrow_mut().begin_block(Some(label)).expect("the last block has ended");
    }
    pub fn branch(&self, to: Id) {
        self.b.borrow_mut().branch(to).expect(IN_BLOCK);
    }
    /// Opens a block that runs only where `condition` holds. Everything meets again at the label this returns.
    pub fn begin_if(&self, condition: V<'_>) -> Id {
        let (then, merge) = (self.label(), self.label());
        self.branch_if(condition, then, merge);
        self.begin(then);
        merge
    }
    pub fn branch_if(&self, condition: V<'_>, then: Id, merge: Id) {
        let mut b = self.b.borrow_mut();
        b.selection_merge(merge, SelectionControl::NONE).expect(IN_BLOCK);
        b.branch_conditional(condition.id, then, merge, []).expect(IN_BLOCK);
    }
    /// Drops the fragment where `condition` holds.
    pub fn kill_if(&self, condition: V<'_>) {
        let merge = self.begin_if(condition);
        self.kill();
        self.begin(merge);
    }
    pub fn kill(&self) {
        self.b.borrow_mut().kill().expect(IN_BLOCK);
    }
    pub fn ret(&self) {
        self.b.borrow_mut().ret().expect(IN_BLOCK);
    }
    pub fn ret_value(&self, value: V<'_>) {
        self.b.borrow_mut().ret_value(value.id).expect(IN_BLOCK);
    }
    /// The value of the block that this one was reached from.
    pub fn phi<'m>(&'m self, from: [(V<'m>, Id); 2]) -> V<'m> {
        let ty = from[0].0.ty;
        let id = self.b.borrow_mut().phi(self.type_id(ty), None, from.map(|(value, block)| (value.id, block)));
        self.value(id.expect(IN_BLOCK), ty)
    }

    // Instructions.

    fn insert(&self, op: Op, ty: Id, operands: Vec<Word>) -> Id {
        let mut b = self.b.borrow_mut();
        let id = b.id();
        b.insert_into_block(InsertPoint::End, Instruction::new(op, Some(ty), Some(id), operands)).expect(IN_BLOCK);
        id
    }
    fn op_id(&self, op: Op, ty: Id, operands: &[Id]) -> Id {
        self.insert(op, ty, ids(operands))
    }
    fn emit(&self, op: Op, ty: Ty, operands: Vec<Word>) -> V<'_> {
        let id = self.insert(op, self.type_id(ty), operands);
        if self.relaxed.get() && ty.0 == Scalar::Float {
            self.decorate(id, Decoration::RelaxedPrecision, &[]);
        }
        self.value(id, ty)
    }
    fn op(&self, op: Op, ty: Ty, operands: &[V<'_>]) -> V<'_> {
        self.emit(op, ty, operands.iter().map(|v| Word::IdRef(v.id)).collect())
    }
    fn glsl(&self, function: Glsl, ty: Ty, operands: &[V<'_>]) -> V<'_> {
        let mut all = vec![Word::IdRef(self.glsl), Word::LiteralExtInstInteger(function as u32)];
        all.extend(operands.iter().map(|v| Word::IdRef(v.id)));
        self.emit(Op::ExtInst, ty, all)
    }
    /// Puts scalars and vectors together.
    pub fn construct<'m>(&'m self, parts: &[V<'m>]) -> V<'m> {
        let ty = Ty(parts[0].ty.0, parts.iter().map(|part| part.ty.1).sum());
        self.op(Op::CompositeConstruct, ty, parts)
    }
    pub fn call(&self, function: Id, returns: Ty) -> V<'_> {
        self.emit(Op::FunctionCall, returns, vec![Word::IdRef(function)])
    }
    /// What `f` writes needs no more than half precision, if `is_enough` says so.
    pub fn relaxed<R>(&self, is_enough: bool, f: impl FnOnce() -> R) -> R {
        let before = self.relaxed.replace(is_enough);
        let result = f();
        self.relaxed.set(before);
        result
    }
}
fn ids(ids: &[Id]) -> Vec<Word> {
    ids.iter().map(|&id| Word::IdRef(id)).collect()
}

impl<'m> PerVertex<'m> {
    pub fn load(self, corner: i32) -> V<'m> {
        let pointer = self.m.pointer(StorageClass::Input, self.m.type_id(self.ty));
        let id = self.m.op_id(Op::AccessChain, pointer, &[self.id, self.m.i32(corner).id]);
        Var { m: self.m, id, ty: self.ty }.load()
    }
}
impl<'m> Var<'m> {
    pub fn load(self) -> V<'m> {
        self.m.emit(Op::Load, self.ty, vec![Word::IdRef(self.id)])
    }
    pub fn store(self, value: V<'_>) {
        assert_eq!(self.ty, value.ty);
        self.m.b.borrow_mut().store(self.id, value.id, None, []).expect(IN_BLOCK);
    }
}

/// Which level of a texture is taken.
#[derive(Clone, Copy)]
pub enum Level<'m> {
    /// The GPU picks it.
    Implicit,
    /// The same, with something added.
    Biased(V<'m>),
    Explicit(V<'m>),
}
/// An image that was loaded from its variable.
#[derive(Clone, Copy)]
pub struct Loaded<'m> {
    m: &'m Module,
    id: Id,
    texel: Ty,
}
impl<'m> Image<'m> {
    /// Can be used only where this block leads to.
    pub fn load(self) -> Loaded<'m> {
        let id = self.m.op_id(Op::Load, self.ty, &[self.id]);
        Loaded { m: self.m, id, texel: Ty(self.texel, 4) }
    }
}
impl<'m> Loaded<'m> {
    fn read(self, op: Op, operands: &[Id]) -> V<'m> {
        let mut all = vec![self.id];
        all.extend(operands);
        self.m.emit(op, self.texel, ids(&all))
    }
    /// A texel of a table.
    pub fn fetch(self, index: V<'m>) -> V<'m> {
        self.read(Op::ImageFetch, &[index.id])
    }
    /// What an input attachment has at this fragment.
    pub fn read_here(self) -> V<'m> {
        self.read(Op::ImageRead, &[self.m.ivec2([0, 0]).id])
    }
    /// The first component of the four texels around a point: those at (0, 1), (1, 1), (1, 0) and (0, 0).
    pub fn gather(self, at: V<'m>) -> V<'m> {
        self.read(Op::ImageGather, &[at.id, self.m.i32(0).id])
    }
    pub fn sample(self, at: V<'m>, level: Level<'m>) -> V<'m> {
        let mut all = ids(&[self.id, at.id]);
        let op = match level {
            Level::Implicit => Op::ImageSampleImplicitLod,
            Level::Biased(bias) => {
                all.extend([Word::ImageOperands(ImageOperands::BIAS), Word::IdRef(bias.id)]);
                Op::ImageSampleImplicitLod
            }
            Level::Explicit(level) => {
                all.extend([Word::ImageOperands(ImageOperands::LOD), Word::IdRef(level.id)]);
                Op::ImageSampleExplicitLod
            }
        };
        self.m.emit(op, self.texel, all)
    }
    /// With the first two coordinates divided by the third.
    pub fn sample_projected(self, at: V<'m>) -> V<'m> {
        self.read(Op::ImageSampleProjImplicitLod, &[at.id])
    }
}

/// The other side of an operation: a value, or a number that takes the shape of the first side.
pub trait Operand<'m>: Copy {
    fn like(self, first: V<'m>) -> V<'m>;
    /// For a multiplication, where a vector can take a scalar.
    fn factor(self, first: V<'m>) -> V<'m> {
        self.like(first)
    }
}
impl<'m> Operand<'m> for V<'m> {
    fn like(self, _: V<'m>) -> V<'m> {
        self
    }
}
impl<'m> Operand<'m> for f32 {
    fn like(self, first: V<'m>) -> V<'m> {
        assert_eq!(first.ty.0, Scalar::Float);
        first.m.splat(first.ty, self.to_bits())
    }
    fn factor(self, first: V<'m>) -> V<'m> {
        first.m.f32(self)
    }
}
impl<'m> Operand<'m> for i32 {
    fn like(self, first: V<'m>) -> V<'m> {
        assert!(matches!(first.ty.0, Scalar::Int | Scalar::Uint));
        first.m.splat(first.ty, self as u32)
    }
}

macro_rules! operators {
    ($($trait:ident $name:ident $float:ident $int:ident)*) => {$(
        impl<'m, R: Operand<'m>> $trait<R> for V<'m> {
            type Output = V<'m>;
            fn $name(self, other: R) -> V<'m> {
                self.arithmetic(Op::$float, Op::$int, other)
            }
        }
    )*};
}
// The division of integers is only right for signed ones, and there are no others.
operators! { Add add FAdd IAdd Sub sub FSub ISub Div div FDiv SDiv }
impl<'m, R: Operand<'m>> Mul<R> for V<'m> {
    type Output = V<'m>;
    fn mul(self, other: R) -> V<'m> {
        let other = other.factor(self);
        if self.ty.1 > 1 && other.ty == Ty::F32 {
            return self.m.op(Op::VectorTimesScalar, self.ty, &[self, other]);
        }
        self.arithmetic(Op::FMul, Op::IMul, other)
    }
}
impl<'m> Sub<V<'m>> for f32 {
    type Output = V<'m>;
    fn sub(self, other: V<'m>) -> V<'m> {
        self.like(other) - other
    }
}
impl<'m> Neg for V<'m> {
    type Output = V<'m>;
    fn neg(self) -> V<'m> {
        assert_eq!(self.ty.0, Scalar::Float);
        self.m.op(Op::FNegate, self.ty, &[self])
    }
}
macro_rules! comparisons {
    ($($(#[$doc:meta])* $name:ident $float:ident $int:ident;)*) => {
        impl<'m> V<'m> {$(
            $(#[$doc])*
            pub fn $name(self, other: impl Operand<'m>) -> V<'m> {
                let other = other.like(self);
                assert_eq!(self.ty, other.ty);
                let op = if self.ty.0 == Scalar::Float { Op::$float } else { Op::$int };
                self.m.op(op, self.ty.of(Scalar::Bool), &[self, other])
            }
        )*}
    };
}
// Integers count as signed.
comparisons! {
    lt FOrdLessThan SLessThan;
    le FOrdLessThanEqual SLessThanEqual;
    gt FOrdGreaterThan SGreaterThan;
    ge FOrdGreaterThanEqual SGreaterThanEqual;
    eq FOrdEqual IEqual;
    /// Also where one of them is not a number.
    ne FUnordNotEqual INotEqual;
}
macro_rules! functions {
    ($($(#[$doc:meta])* $name:ident($($arg:ident),*) $glsl:ident;)*) => {
        impl<'m> V<'m> {$(
            $(#[$doc])*
            pub fn $name(self, $($arg: impl Operand<'m>),*) -> V<'m> {
                let all = [self, $($arg.like(self)),*];
                assert!(all.iter().all(|v| v.ty == self.ty && v.ty.0 == Scalar::Float));
                self.m.glsl(Glsl::$glsl, self.ty, &all)
            }
        )*}
    };
}
functions! {
    abs() FAbs;
    sign() FSign;
    floor() Floor;
    fract() Fract;
    round() Round;
    sqrt() Sqrt;
    inverse_sqrt() InverseSqrt;
    log2() Log2;
    normalize() Normalize;
    cross(other) Cross;
    min(other) FMin;
    max(other) FMax;
    clamp(low, high) FClamp;
    /// `self * factor + summand`
    mul_add(factor, summand) Fma;
}

impl<'m> V<'m> {
    fn arithmetic(self, float: Op, int: Op, other: impl Operand<'m>) -> V<'m> {
        let other = other.like(self);
        assert_eq!(self.ty, other.ty);
        let op = if self.ty.0 == Scalar::Float { float } else { int };
        self.m.op(op, self.ty, &[self, other])
    }
    pub fn noted(self, known: Known) -> Self {
        Self { known, ..self }
    }
    pub fn is_rounded(self) -> bool {
        self.known != Known::Nothing
    }

    // Vectors. What is known of a value holds for the components picked from it.

    pub fn at(self, n: u32) -> V<'m> {
        assert!(n < self.ty.1);
        let ty = Ty(self.ty.0, 1);
        self.m.emit(Op::CompositeExtract, ty, vec![Word::IdRef(self.id), Word::LiteralBit32(n)]).noted(self.known)
    }
    pub fn swizzle(self, from: &[u32]) -> V<'m> {
        self.shuffle(self, from)
    }
    pub fn xy(self) -> V<'m> {
        self.swizzle(&[0, 1])
    }
    pub fn rgb(self) -> V<'m> {
        self.swizzle(&[0, 1, 2])
    }
    /// Components of two vectors, those of the second counted on from the first.
    pub fn shuffle(self, other: V<'m>, from: &[u32]) -> V<'m> {
        let mut operands = ids(&[self.id, other.id]);
        operands.extend(from.iter().map(|&n| Word::LiteralBit32(n)));
        let known = match (self.known, other.known) {
            (a, b) if a == b => a,
            (Known::Nothing, _) | (_, Known::Nothing) => Known::Nothing,
            _ => Known::Rounded,
        };
        self.m.emit(Op::VectorShuffle, Ty(self.ty.0, from.len() as u32), operands).noted(known)
    }
    /// The vector with one component exchanged.
    pub fn with(self, n: u32, value: V<'m>) -> V<'m> {
        let operands = vec![Word::IdRef(value.id), Word::IdRef(self.id), Word::LiteralBit32(n)];
        self.m.emit(Op::CompositeInsert, self.ty, operands)
    }
    /// A vector with this scalar in all components.
    pub fn repeat(self, len: usize) -> V<'m> {
        self.m.construct(&[self; 4][..len])
    }
    pub fn dot(self, other: V<'m>) -> V<'m> {
        assert_eq!(self.ty, other.ty);
        self.m.op(Op::Dot, Ty::F32, &[self, other])
    }
    pub fn derivative_x(self) -> V<'m> {
        self.m.op(Op::DPdx, self.ty, &[self])
    }
    pub fn derivative_y(self) -> V<'m> {
        self.m.op(Op::DPdy, self.ty, &[self])
    }
    pub fn length(self) -> V<'m> {
        self.m.glsl(Glsl::Length, Ty::F32, &[self])
    }
    /// From this one at a factor of 0 to `other` at 1.
    pub fn mix(self, other: V<'m>, factor: V<'m>) -> V<'m> {
        assert!(self.ty == other.ty && self.ty == factor.ty);
        self.m.glsl(Glsl::FMix, self.ty, &[self, other, factor])
    }
    /// Clamped to 0 to 1, which leaves what is known of it as it is.
    pub fn saturate(self) -> V<'m> {
        self.clamp(0.0, 1.0).noted(self.known)
    }

    // Integers and bools.

    pub fn to_int(self) -> V<'m> {
        assert_eq!(self.ty.0, Scalar::Float);
        self.m.op(Op::ConvertFToS, self.ty.of(Scalar::Int), &[self])
    }
    pub fn to_float(self) -> V<'m> {
        let op = if self.ty.0 == Scalar::Uint { Op::ConvertUToF } else { Op::ConvertSToF };
        self.m.op(op, self.ty.of(Scalar::Float), &[self])
    }
    /// The same bits without a sign.
    pub fn to_uint_bits(self) -> V<'m> {
        self.m.op(Op::Bitcast, self.ty.of(Scalar::Uint), &[self])
    }
    /// With the sign of `other`.
    pub fn modulo(self, other: i32) -> V<'m> {
        self.arithmetic(Op::FMod, Op::SMod, other.like(self))
    }
    pub fn and(self, other: i32) -> V<'m> {
        self.m.op(Op::BitwiseAnd, self.ty, &[self, other.like(self)])
    }
    pub fn xor(self, other: V<'m>) -> V<'m> {
        self.m.op(Op::BitwiseXor, self.ty, &[self, other])
    }
    pub fn shift_right_unsigned(self, by: i32) -> V<'m> {
        self.m.op(Op::ShiftRightLogical, self.ty, &[self, self.m.i32(by)])
    }
    pub fn shift_right_signed(self, by: V<'m>) -> V<'m> {
        self.m.op(Op::ShiftRightArithmetic, self.ty, &[self, by])
    }
    /// Whether an integer without a sign is not above another.
    pub fn le_unsigned(self, other: V<'m>) -> V<'m> {
        assert!(self.ty == Ty::U32 && other.ty == Ty::U32);
        self.m.op(Op::ULessThanEqual, Ty::BOOL, &[self, other])
    }
    pub fn max_signed(self, other: i32) -> V<'m> {
        self.m.glsl(Glsl::SMax, self.ty, &[other.like(self), self])
    }
    pub fn any(self) -> V<'m> {
        self.m.op(Op::Any, Ty::BOOL, &[self])
    }
    pub fn all(self) -> V<'m> {
        self.m.op(Op::All, Ty::BOOL, &[self])
    }
    pub fn not(self) -> V<'m> {
        self.m.op(Op::LogicalNot, self.ty, &[self])
    }
    /// One of two values, or for a vector one component of each.
    pub fn select(self, yes: V<'m>, no: V<'m>) -> V<'m> {
        assert!(yes.ty == no.ty && self.ty == yes.ty.of(Scalar::Bool));
        self.m.op(Op::Select, yes.ty, &[self, yes, no])
    }
}
