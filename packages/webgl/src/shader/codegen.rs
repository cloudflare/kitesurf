// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared IR builder for registers, scopes, structs, arrays, and masked control flow.
//! A value is a list of registers, one per scalar component, so swizzles, constructors, scalar
//! broadcasts and matrix columns emit no ops. Matrices are column-major and may be non-square;
//! structs and arrays are flattened into lane ranges. Booleans are lane masks.

use std::collections::HashMap;
use std::fmt;

use super::builtins::SamplerKind;
use super::ir::{
    BitOp, BitUnOp, IntBinOp, IntUnOp, Op, Precision, RawShader, ShaderReflection, ShaderStage,
};

/// Register indices are `u16`; the VM allocates 64 bytes per register.
const MAX_REGS: usize = u16::MAX as usize;
/// Most unoptimized ops one stage may emit, so a pathological source fails instead of growing.
pub(crate) const MAX_RAW_OPS: usize = 65_536;
/// Most calls one stage may inline, so a diamond call graph fails instead of running 2^n bodies.
/// Large generated shaders with nested comparison helpers stay under this bound.
pub(crate) const MAX_INLINED_CALLS: usize = 2048;
/// Most scalar registers one array type may span, which keeps every derived size exact.
pub(crate) const MAX_ARRAY_LANES: usize = u16::MAX as usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Float,
    /// Integers (and unsigned integers) are stored as whole `f32` values: exact up to 2^24.
    Int,
    Bool,
}

/// A GLSL type after resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    /// A scalar (`n == 1`) or a vector of `n` components.
    Vec(Kind, u8),
    /// A float matrix of `cols` columns of `rows` rows, column-major.
    Mat { cols: u8, rows: u8 },
    /// A fixed-size array of `len` elements.
    Array { elem: Box<Ty>, len: u32 },
    /// A struct flattened into `lanes` scalar registers; `id` indexes the builder's table.
    Struct { id: u16, lanes: u16 },
}

impl Ty {
    pub const FLOAT: Ty = Ty::Vec(Kind::Float, 1);
    pub const INT: Ty = Ty::Vec(Kind::Int, 1);
    pub const BOOL: Ty = Ty::Vec(Kind::Bool, 1);

    pub const fn vec(n: u8) -> Ty {
        Ty::Vec(Kind::Float, n)
    }

    pub const fn mat(cols: u8, rows: u8) -> Ty {
        Ty::Mat { cols, rows }
    }

    pub fn array(elem: Ty, len: u32) -> Ty {
        Ty::Array {
            elem: Box::new(elem),
            len,
        }
    }

    pub fn lanes(&self) -> usize {
        match self {
            Ty::Vec(_, n) => *n as usize,
            Ty::Mat { cols, rows } => (*cols as usize) * (*rows as usize),
            // `checked_mul` plus the cap keeps every derived size exact on wasm32.
            Ty::Array { elem, len } => elem
                .lanes()
                .checked_mul(*len as usize)
                .unwrap_or(MAX_ARRAY_LANES)
                .min(MAX_ARRAY_LANES),
            Ty::Struct { lanes, .. } => *lanes as usize,
        }
    }

    /// The exact scalar count, or `None` when the product cannot fit a `usize`. `lanes` saturates,
    /// so a type past the register file keeps a length that no longer matches its elements;
    /// declarations check this before allocating or slicing, which keeps `Val::part` in bounds.
    pub fn checked_lanes(&self) -> Option<usize> {
        match self {
            Ty::Vec(_, n) => Some(*n as usize),
            Ty::Mat { cols, rows } => Some(*cols as usize * *rows as usize),
            Ty::Array { elem, len } => elem.checked_lanes()?.checked_mul(*len as usize),
            Ty::Struct { lanes, .. } => Some(*lanes as usize),
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Ty::Vec(kind, _) => *kind,
            Ty::Mat { .. } => Kind::Float,
            Ty::Array { elem, .. } => elem.kind(),
            Ty::Struct { .. } => Kind::Float,
        }
    }

    pub fn is_scalar(&self) -> bool {
        matches!(self, Ty::Vec(_, 1))
    }

    pub fn is_float(&self) -> bool {
        self.kind() == Kind::Float && !matches!(self, Ty::Struct { .. })
    }

    fn with_kind(&self, kind: Kind) -> Ty {
        match self {
            Ty::Vec(_, n) => Ty::Vec(kind, *n),
            other => other.clone(),
        }
    }

    fn same_shape(&self, other: &Ty) -> bool {
        match (self, other) {
            (Ty::Vec(_, a), Ty::Vec(_, b)) => a == b,
            (Ty::Mat { cols: c1, rows: r1 }, Ty::Mat { cols: c2, rows: r2 }) => {
                c1 == c2 && r1 == r2
            }
            (Ty::Array { elem: e1, len: l1 }, Ty::Array { elem: e2, len: l2 }) => {
                l1 == l2 && e1.same_shape(e2)
            }
            (Ty::Struct { id: i1, .. }, Ty::Struct { id: i2, .. }) => i1 == i2,
            _ => false,
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Vec(Kind::Float, 1) => write!(f, "float"),
            Ty::Vec(Kind::Int, 1) => write!(f, "int"),
            Ty::Vec(Kind::Bool, 1) => write!(f, "bool"),
            Ty::Vec(Kind::Float, n) => write!(f, "vec{n}"),
            Ty::Vec(Kind::Int, n) => write!(f, "ivec{n}"),
            Ty::Vec(Kind::Bool, n) => write!(f, "bvec{n}"),
            Ty::Mat { cols, rows } if cols == rows => write!(f, "mat{cols}"),
            Ty::Mat { cols, rows } => write!(f, "mat{cols}x{rows}"),
            Ty::Array { elem, len } => write!(f, "{elem}[{len}]"),
            Ty::Struct { .. } => write!(f, "struct"),
        }
    }
}

/// Who else may read or write a value's registers, which decides whether binding it to a name
/// needs a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Freshly allocated consecutive registers that nothing else refers to.
    Fresh,
    /// Registers that keep their value: constants, uniforms, immutable bindings, and shared
    /// parts of expression results.
    Fixed,
    /// Includes a register of a mutable variable, which a later assignment may change.
    Var,
}

impl Origin {
    fn shared(self) -> Origin {
        if self == Origin::Var {
            Origin::Var
        } else {
            Origin::Fixed
        }
    }

    fn join(self, other: Origin) -> Origin {
        if self == Origin::Var || other == Origin::Var {
            Origin::Var
        } else {
            Origin::Fixed
        }
    }
}

#[derive(Clone, Debug)]
pub struct Val {
    pub ty: Ty,
    pub origin: Origin,
    lanes: Vec<u16>,
}

impl Val {
    pub(crate) fn new(ty: Ty, origin: Origin, lanes: &[u16]) -> Val {
        Val {
            ty,
            origin,
            lanes: lanes.to_vec(),
        }
    }

    fn owned(ty: Ty, origin: Origin, lanes: Vec<u16>) -> Val {
        Val { ty, origin, lanes }
    }

    pub fn lanes(&self) -> &[u16] {
        &self.lanes
    }

    pub fn lane(&self, i: usize) -> u16 {
        self.lanes.get(i).copied().unwrap_or(0)
    }

    /// The first register, if the components sit in consecutive registers.
    pub fn base(&self) -> Option<u16> {
        let (&first, rest) = self.lanes.split_first()?;
        rest.iter()
            .enumerate()
            .all(|(i, &r)| first.checked_add(i as u16 + 1) == Some(r))
            .then_some(first)
    }

    pub fn retyped(self, ty: Ty) -> Val {
        Val { ty, ..self }
    }

    /// The `ty`-shaped slice of this value starting at lane `start`, or `None` when it runs past
    /// the value's registers.
    pub(crate) fn try_part(&self, ty: Ty, start: usize) -> Option<Val> {
        let lanes = self.lanes.get(start..start.checked_add(ty.lanes())?)?;
        Some(Val::new(ty, self.origin.shared(), lanes))
    }

    /// `try_part` for callers that cannot report a failure. A slice past the registers is a bug
    /// that the declaration-time lane check prevents; falling back to register 0 keeps the
    /// result well formed instead of panicking inside the compiler.
    pub(crate) fn part(&self, ty: Ty, start: usize) -> Val {
        match self.try_part(ty.clone(), start) {
            Some(v) => v,
            None => {
                let n = ty.lanes();
                Val::owned(ty, self.origin.shared(), vec![0; n])
            }
        }
    }
}

#[derive(Clone)]
pub struct Binding {
    pub val: Val,
    pub mutable: bool,
    /// The mask depth where the variable was declared. See `Builder::mov`.
    pub depth: usize,
    /// Source token index of a global declaration; zero for locals and builtins.
    pub decl_pos: usize,
}

impl Binding {
    pub fn value(&self) -> Val {
        if self.mutable {
            Val {
                origin: Origin::Var,
                ..self.val.clone()
            }
        } else {
            self.val.clone()
        }
    }
}

/// One step of a `Place` path relative to the selected value before it.
#[derive(Clone)]
enum PlaceStep {
    /// Static lane slice of the current value.
    Part { offset: usize, ty: Ty },
    /// Element or column selected at run time by a scalar index.
    Index(Val),
    /// Component picks of the current vector value.
    Swizzle { picks: Vec<usize>, ty: Ty },
}

/// An assignable location: a value's registers plus a path of static slices and dynamic
/// element indices applied to it.
#[derive(Clone)]
pub struct Place {
    root: Val,
    steps: Vec<PlaceStep>,
    ty: Ty,
    /// The mask depth of the variable's declaration.
    depth: usize,
}

impl Place {
    /// The place as a mutable binding, for an `out` parameter; `None` if dynamically indexed.
    pub fn as_binding(&self) -> Option<Binding> {
        self.steps.is_empty().then_some(Binding {
            val: self.root.clone(),
            mutable: true,
            depth: self.depth,
            decl_pos: 0,
        })
    }

    pub fn ty(&self) -> Ty {
        self.ty.clone()
    }

    /// The first registers the path starts from, used for signedness checks.
    pub fn root(&self) -> &Val {
        &self.root
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    /// Truncated remainder `a - b * trunc(a / b)`: GLSL ES 3.00 integer `%`.
    Rem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

/// An open `if`, `else` or gate: a pushed mask that `end_if` pops.
pub struct Branch {
    push_at: usize,
    else_at: Option<usize>,
}

/// An open loop: `start` is where each iteration re-tests the condition.
pub struct Loop {
    start: u32,
    test_at: Option<usize>,
}

/// One field of a struct: its type and scalar offset from the struct's first register.
#[derive(Clone, Debug)]
pub struct StructField {
    pub name: String,
    pub ty: Ty,
    pub offset: usize,
    pub precision: Option<Precision>,
    /// True when the field was declared `uint` or `uvec*`.
    pub unsigned: bool,
    /// Sampler kind for an opaque field, whose `ty` is a one-lane placeholder.
    pub sampler: Option<SamplerKind>,
}

/// Declaration of one struct field, before layout assigns its offset.
#[derive(Clone, Debug)]
pub struct StructFieldInit {
    pub name: String,
    pub ty: Ty,
    pub precision: Option<Precision>,
    pub unsigned: bool,
    pub sampler: Option<SamplerKind>,
}

#[derive(Clone, Debug)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<StructField>,
    pub lanes: usize,
    /// Source token index where the struct was declared; zero for builtins.
    pub decl_pos: usize,
}

#[derive(Clone)]
pub struct Builder {
    ops: Vec<Op>,
    next_reg: usize,
    /// Set when a register index would wrap; `finish` then fails instead of emitting aliases.
    reg_overflow: bool,
    /// Set when the op stream passed `MAX_RAW_OPS`; `finish` then fails and pushes stop.
    op_overflow: bool,
    /// The first hard limit the lowering crossed; `check` stops it before more work is done.
    aborted: Option<String>,
    /// Calls inlined so far, capped by `MAX_INLINED_CALLS`.
    inlined_calls: usize,
    /// Deduplicated constants (register bits -> register), loaded once per strip.
    const_pool: HashMap<u32, u16>,
    /// Exact 32-bit register pattern of each constant lane; the value's kind interprets it.
    const_vals: HashMap<u16, u32>,
    const_inits: Vec<(u16, f32)>,
    /// Deduplicated uniforms (uniform index -> register), loaded once per strip.
    uniform_pool: HashMap<u16, u16>,
    /// Reverse of `uniform_pool` (register -> uniform index), for indexed uniform loads.
    uniform_regs: HashMap<u16, u16>,
    uniform_inits: Vec<(u16, u16)>,
    scopes: Vec<HashMap<String, Binding>>,
    /// Lexical struct names per scope; values index `structs`.
    struct_scopes: Vec<HashMap<String, u16>>,
    /// Lookups skip the scopes below this one, except the global scope 0, so an inlined
    /// function body sees only globals and its own names.
    scope_floor: usize,
    /// Open branches, loops and gates: above 0, assignments may have to keep the values of
    /// inactive lanes.
    mask_depth: usize,
    structs: Vec<StructDef>,
}

impl Builder {
    pub fn new() -> Builder {
        Builder {
            ops: Vec::with_capacity(64),
            next_reg: 0,
            reg_overflow: false,
            op_overflow: false,
            aborted: None,
            inlined_calls: 0,
            const_pool: HashMap::new(),
            const_vals: HashMap::new(),
            const_inits: Vec::with_capacity(8),
            uniform_pool: HashMap::new(),
            uniform_regs: HashMap::new(),
            uniform_inits: Vec::with_capacity(8),
            scopes: vec![HashMap::new()],
            struct_scopes: vec![HashMap::new()],
            scope_floor: 0,
            mask_depth: 0,
            structs: Vec::new(),
        }
    }

    pub fn finish(
        mut self,
        stage: ShaderStage,
        reflection: ShaderReflection,
    ) -> Result<RawShader, String> {
        if let Some(reason) = self.aborted {
            return Err(reason);
        }
        if self.reg_overflow || self.next_reg >= MAX_REGS {
            return Err(err_register_overflow(self.next_reg));
        }
        if self.op_overflow || self.ops.len() > MAX_RAW_OPS {
            return Err(err_too_many_ops());
        }
        let one_reg = self.const_f32(1.0).lane(0);
        Ok(RawShader {
            stage,
            ops: self.ops,
            num_regs: self.next_reg as u16,
            const_inits: self.const_inits,
            uniform_inits: self.uniform_inits,
            one_reg,
            reflection,
        })
    }

    /// Records the first hard limit the lowering crossed; later failures keep that reason.
    fn abort(&mut self, reason: String) {
        if self.aborted.is_none() {
            self.aborted = Some(reason);
        }
    }

    /// Fails once a limit is crossed, so the frontend stops instead of compiling more bodies.
    pub fn check(&self) -> Result<(), String> {
        match &self.aborted {
            Some(reason) => Err(reason.clone()),
            None => Ok(()),
        }
    }

    /// Counts one inlined call; a stage may inline at most `MAX_INLINED_CALLS` of them.
    pub fn begin_inline(&mut self) -> Result<(), String> {
        self.check()?;
        self.inlined_calls += 1;
        if self.inlined_calls > MAX_INLINED_CALLS {
            let reason = err_too_many_inlines();
            self.abort(reason.clone());
            return Err(reason);
        }
        Ok(())
    }

    /// Rejects a value whose exact scalar count cannot fit the register file, before it is
    /// allocated or sliced.
    pub fn check_lanes(&self, ty: &Ty, what: &str) -> Result<(), String> {
        match ty.checked_lanes() {
            Some(n) if n <= MAX_REGS => Ok(()),
            _ => Err(err_lanes_too_large(what, ty)),
        }
    }

    /// Appends `op` unless the stream is already at `MAX_RAW_OPS`; the cap bounds memory during
    /// compilation instead of only at `finish`.
    fn push(&mut self, op: Op) {
        if self.aborted.is_some() {
            return;
        }
        if self.ops.len() >= MAX_RAW_OPS {
            self.op_overflow = true;
            self.abort(err_too_many_ops());
            return;
        }
        self.ops.push(op);
    }

    pub fn emit(&mut self, op: Op) {
        self.push(op);
    }

    pub fn ops(&self) -> &[Op] {
        &self.ops
    }

    // -- Registers, constants and uniforms ------------------------------------------------

    /// Fresh consecutive registers. A type past the register file aborts the lowering; `finish`
    /// then reports it instead of aliasing lanes.
    pub fn alloc(&mut self, ty: &Ty) -> Val {
        let lanes = ty.checked_lanes().unwrap_or(MAX_REGS + 1);
        if lanes > MAX_REGS {
            self.abort(err_ty_too_many_regs(ty));
            return Val::owned(ty.clone(), Origin::Fresh, vec![0; ty.lanes()]);
        }
        let base = self.next_reg;
        self.next_reg = self.next_reg.saturating_add(lanes);
        if self.next_reg >= MAX_REGS {
            self.reg_overflow = true;
            self.abort(err_register_limit());
        }
        let lanes: Vec<u16> = (0..lanes)
            .map(|i| u16::try_from(base + i).unwrap_or(u16::MAX))
            .collect();
        Val::owned(ty.clone(), Origin::Fresh, lanes)
    }

    /// One fresh scalar register, without the single-lane value wrapper.
    fn alloc_reg(&mut self) -> u16 {
        let base = self.next_reg;
        self.next_reg = self.next_reg.saturating_add(1);
        if self.next_reg >= MAX_REGS {
            self.reg_overflow = true;
            self.abort(err_register_limit());
        }
        u16::try_from(base).unwrap_or(u16::MAX)
    }

    fn emit_lanes(&mut self, ty: &Ty, mut op: impl FnMut(u16, usize) -> Op) -> Val {
        let dst = self.alloc(ty);
        for l in 0..ty.lanes() {
            self.push(op(dst.lane(l), l));
        }
        dst
    }

    fn const_bits(&mut self, bits: u32) -> u16 {
        if let Some(&reg) = self.const_pool.get(&bits) {
            return reg;
        }
        let reg = self.alloc_reg();
        let val = f32::from_bits(bits);
        self.const_pool.insert(bits, reg);
        self.const_vals.insert(reg, bits);
        self.const_inits.push((reg, val));
        reg
    }

    pub fn const_f32(&mut self, v: f32) -> Val {
        self.constant(Kind::Float, v)
    }

    pub fn const_i32(&mut self, n: i32) -> Val {
        let reg = self.const_bits(n as u32);
        Val::new(Ty::INT, Origin::Fixed, &[reg])
    }

    pub fn const_u32(&mut self, n: u32) -> Val {
        let reg = self.const_bits(n);
        Val::new(Ty::INT, Origin::Fixed, &[reg])
    }

    pub fn constant(&mut self, kind: Kind, v: f32) -> Val {
        let reg = match kind {
            Kind::Float => self.const_bits(v.to_bits()),
            Kind::Int => self.const_bits((v as i32) as u32),
            Kind::Bool => return self.const_bool(v != 0.0),
        };
        Val::new(Ty::Vec(kind, 1), Origin::Fixed, &[reg])
    }

    pub fn const_bool(&mut self, b: bool) -> Val {
        let reg = self.const_bits(if b { u32::MAX } else { 0 });
        Val::new(Ty::BOOL, Origin::Fixed, &[reg])
    }

    /// Raw 32-bit pattern of each lane, when all are known constants.
    pub(crate) fn const_bits_lanes(&self, v: &Val) -> Option<Vec<u32>> {
        v.lanes()
            .iter()
            .map(|&r| self.const_vals.get(&r).copied())
            .collect()
    }

    pub(crate) fn record_const_bits(&mut self, v: &Val, values: &[u32]) {
        for (&r, &bits) in v.lanes().iter().zip(values) {
            self.const_vals.insert(r, bits);
        }
    }

    /// Compile-time values of each lane, interpreted by the value's kind.
    pub(crate) fn const_lanes(&self, v: &Val) -> Option<Vec<f32>> {
        let bits = self.const_bits_lanes(v)?;
        let kind = v.ty.kind();
        Some(
            bits.into_iter()
                .map(|b| match kind {
                    Kind::Float => f32::from_bits(b),
                    Kind::Int => (b as i32) as f32,
                    Kind::Bool => {
                        if b != 0 {
                            1.0
                        } else {
                            0.0
                        }
                    }
                })
                .collect(),
        )
    }

    pub(crate) fn record_const_lanes(&mut self, v: &Val, values: &[f32]) {
        let kind = v.ty.kind();
        let bits: Vec<u32> = values
            .iter()
            .map(|&x| match kind {
                Kind::Float => x.to_bits(),
                Kind::Int => (x as i32) as u32,
                Kind::Bool => {
                    if x != 0.0 {
                        u32::MAX
                    } else {
                        0
                    }
                }
            })
            .collect();
        self.record_const_bits(v, &bits);
    }

    /// The value of a scalar constant, as known at compile time.
    pub fn const_value(&self, v: &Val) -> Option<f32> {
        if !v.ty.is_scalar() {
            return None;
        }
        let bits = *self.const_vals.get(&v.lane(0))?;
        Some(match v.ty.kind() {
            Kind::Float => f32::from_bits(bits),
            Kind::Int => (bits as i32) as f32,
            Kind::Bool => {
                if bits != 0 {
                    1.0
                } else {
                    0.0
                }
            }
        })
    }

    /// The integer value of a scalar constant, if it is one.
    pub fn const_int(&self, v: &Val) -> Option<i64> {
        if !v.ty.is_scalar() {
            return None;
        }
        let bits = *self.const_vals.get(&v.lane(0))?;
        Some(match v.ty.kind() {
            Kind::Int => i64::from(bits as i32),
            Kind::Float => f32::from_bits(bits) as i64,
            Kind::Bool => i64::from(bits != 0),
        })
    }

    /// The integer value of a scalar constant, unsigned when `unsigned` is set.
    pub fn const_int_typed(&self, v: &Val, unsigned: bool) -> Option<i64> {
        if unsigned && v.ty.is_scalar() && v.ty.kind() == Kind::Int {
            return self.const_vals.get(&v.lane(0)).map(|&bits| i64::from(bits));
        }
        self.const_int(v)
    }

    pub fn uniform(&mut self, idx: u16) -> Val {
        let reg = match self.uniform_pool.get(&idx) {
            Some(&reg) => reg,
            None => {
                let reg = self.alloc_reg();
                self.uniform_pool.insert(idx, reg);
                self.uniform_regs.insert(reg, idx);
                self.uniform_inits.push((reg, idx));
                reg
            }
        };
        Val::new(Ty::FLOAT, Origin::Fixed, &[reg])
    }

    /// A uniform of `ty` at flat offsets `base..base + ty.lanes()`, loaded once.
    pub fn uniform_value(&mut self, ty: &Ty, base: u16) -> Val {
        let lanes: Vec<u16> = (0..ty.lanes())
            .map(|i| self.uniform(base + i as u16).lane(0))
            .collect();
        Val::owned(ty.clone(), Origin::Fixed, lanes)
    }

    pub fn load_builtin(&mut self, id: u8) -> Val {
        self.emit_lanes(&Ty::FLOAT, |dst, _| Op::LoadBuiltin { dst, id })
    }

    /// Loads `ty` from stage input slots `slot..slot + ty.lanes()`.
    pub fn load_input(&mut self, ty: &Ty, slot: u16) -> Val {
        let v = self.alloc(ty);
        for l in 0..ty.lanes() {
            self.push(Op::LoadInput {
                dst: v.lane(l),
                slot: slot + l as u16,
            });
        }
        v
    }

    /// Stores `v` into stage output slots `base..base + v.ty.lanes()`.
    pub fn store_output(&mut self, base: u16, v: &Val) {
        for l in 0..v.ty.lanes() {
            self.push(Op::StoreOutput {
                slot: base + l as u16,
                src: v.lane(l),
            });
        }
    }

    /// Joins scalar or vector parts into one value of `ty`, without ops.
    pub fn join(&self, ty: &Ty, parts: &[Val]) -> Result<Val, String> {
        let mut lanes: Vec<u16> = parts
            .iter()
            .flat_map(|p| p.lanes().iter().copied())
            .collect();
        if lanes.len() < ty.lanes() {
            return Err(err_not_enough_data(ty));
        }
        let origin = parts.iter().fold(Origin::Fixed, |o, p| o.join(p.origin));
        lanes.truncate(ty.lanes());
        Ok(Val::owned(ty.clone(), origin, lanes))
    }

    /// `v` in consecutive registers, copying it if needed (for ops that read a register range).
    pub fn contiguous(&mut self, v: &Val) -> Val {
        if v.base().is_some() {
            v.clone()
        } else {
            self.copy(v)
        }
    }

    pub fn copy(&mut self, v: &Val) -> Val {
        self.emit_lanes(&v.ty, |dst, l| Op::Mov {
            dst,
            src: v.lane(l),
        })
    }

    /// A zero value of `ty`, shared across every lane.
    pub fn zero(&mut self, ty: &Ty) -> Val {
        let zero = self.constant(ty.kind(), 0.0);
        self.broadcast(&zero, ty)
    }

    // -- Scopes and names -------------------------------------------------------------------

    pub fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.struct_scopes.push(HashMap::new());
    }

    pub fn pop_scope(&mut self) {
        self.scopes.pop();
        self.struct_scopes.pop();
    }

    pub fn declared_in_innermost_scope(&self, name: &str) -> bool {
        self.scopes.last().is_some_and(|s| s.contains_key(name))
    }

    pub fn in_global_scope(&self) -> bool {
        self.scopes.len() <= 1
    }

    /// Opens the scope of an inlined function body; returns the state for `leave_function`.
    pub fn enter_function(&mut self) -> usize {
        self.scopes.push(HashMap::new());
        self.struct_scopes.push(HashMap::new());
        std::mem::replace(&mut self.scope_floor, self.scopes.len() - 1)
    }

    pub fn leave_function(&mut self, saved_floor: usize) {
        self.scopes.truncate(self.scope_floor);
        self.struct_scopes.truncate(self.scope_floor);
        self.scope_floor = saved_floor;
    }

    pub fn lookup(&self, name: &str) -> Option<Binding> {
        self.lookup_ref(name).cloned()
    }

    pub(crate) fn lookup_ref(&self, name: &str) -> Option<&Binding> {
        let visible = self
            .scopes
            .get(self.scope_floor..)
            .unwrap_or(&[])
            .iter()
            .rev();
        let global = (self.scope_floor > 0)
            .then(|| self.scopes.first())
            .flatten();
        visible.chain(global).find_map(|scope| scope.get(name))
    }

    /// `lookup_ref` at source token `pos`: globals declared after `pos` are not yet visible.
    pub(crate) fn lookup_ref_at(&self, name: &str, pos: usize) -> Option<&Binding> {
        let binding = self.lookup_ref(name)?;
        if binding.decl_pos != 0 && binding.decl_pos > pos {
            return None;
        }
        Some(binding)
    }

    pub fn bind(&mut self, name: String, binding: Binding) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, binding);
        }
    }

    /// Declares `name` as `v`. A mutable variable takes over a fresh value's registers and
    /// copies anything else; an immutable one aliases `v` unless a later assignment could
    /// change `v`, which a snapshot copy prevents.
    pub fn declare(&mut self, name: String, v: Val, mutable: bool) -> Binding {
        self.declare_at(name, v, mutable, 0)
    }

    /// Declares a global binding whose source position guards uses before its declaration.
    pub fn declare_at(&mut self, name: String, v: Val, mutable: bool, decl_pos: usize) -> Binding {
        let needs_copy = if mutable {
            v.origin != Origin::Fresh
        } else {
            v.origin == Origin::Var
        };
        let val = if needs_copy { self.copy(&v) } else { v };
        let origin = if mutable { Origin::Var } else { Origin::Fixed };
        let Val { ty, lanes, .. } = val;
        let binding = Binding {
            val: Val::owned(ty, origin, lanes),
            mutable,
            depth: self.mask_depth,
            decl_pos,
        };
        self.bind(name, binding.clone());
        binding
    }

    // -- Structs ----------------------------------------------------------------------------

    pub fn define_struct(
        &mut self,
        name: &str,
        fields: Vec<StructFieldInit>,
    ) -> Result<Ty, String> {
        self.define_struct_at(name, fields, 0)
    }

    /// Defines a source struct whose declaration position guards uses before it.
    pub fn define_struct_at(
        &mut self,
        name: &str,
        fields: Vec<StructFieldInit>,
        decl_pos: usize,
    ) -> Result<Ty, String> {
        if self
            .struct_scopes
            .last()
            .is_some_and(|scope| scope.contains_key(name))
        {
            return Err(format!("struct '{name}' is already defined in this scope"));
        }
        let (ty, id) = self.add_struct(name, fields, decl_pos)?;
        if let Some(scope) = self.struct_scopes.last_mut() {
            scope.insert(name.to_string(), id);
        }
        Ok(ty)
    }

    /// Defines an interface block's internal struct type without making its block name
    /// visible as a user type: block names are not type names in GLSL.
    pub fn define_interface_block(
        &mut self,
        name: &str,
        fields: Vec<StructFieldInit>,
    ) -> Result<Ty, String> {
        self.add_struct(name, fields, 0).map(|(ty, _)| ty)
    }

    fn add_struct(
        &mut self,
        name: &str,
        fields: Vec<StructFieldInit>,
        decl_pos: usize,
    ) -> Result<(Ty, u16), String> {
        let mut offset = 0;
        let mut resolved = Vec::with_capacity(fields.len());
        for field in fields {
            let start = offset;
            offset += field.ty.lanes();
            resolved.push(StructField {
                name: field.name,
                ty: field.ty,
                offset: start,
                precision: field.precision,
                unsigned: field.unsigned,
                sampler: field.sampler,
            });
        }
        let lanes = u16::try_from(offset)
            .map_err(|_| format!("struct '{name}' needs {offset} scalars; the limit is 65535"))?;
        let id = self.structs.len() as u16;
        self.structs.push(StructDef {
            name: name.to_string(),
            fields: resolved,
            lanes: offset,
            decl_pos,
        });
        Ok((Ty::Struct { id, lanes }, id))
    }

    pub fn struct_named(&self, name: &str) -> Option<Ty> {
        let visible = self
            .struct_scopes
            .get(self.scope_floor..)
            .unwrap_or(&[])
            .iter()
            .rev();
        let global = (self.scope_floor > 0)
            .then(|| self.struct_scopes.first())
            .flatten();
        let id = visible
            .chain(global)
            .find_map(|scope| scope.get(name).copied())?;
        let def = self.structs.get(id as usize)?;
        Some(Ty::Struct {
            id,
            lanes: u16::try_from(def.lanes).unwrap_or(u16::MAX),
        })
    }

    pub fn struct_def(&self, ty: &Ty) -> Option<&StructDef> {
        match ty {
            Ty::Struct { id, .. } => self.structs.get(*id as usize),
            _ => None,
        }
    }

    /// True when struct field `name` of `ty` is an unsigned integer field.
    pub fn field_unsigned(&self, ty: &Ty, name: &str) -> Option<bool> {
        let def = self.struct_def(ty)?;
        let field = def.fields.iter().find(|field| field.name == name)?;
        Some(field.unsigned && field.ty.kind() == Kind::Int)
    }

    /// True when every lane of `v` is a uniform slot.
    pub fn is_uniform_value(&self, v: &Val) -> bool {
        v.lanes()
            .iter()
            .all(|lane| self.uniform_regs.contains_key(lane))
    }

    /// The type and scalar offset of field `name` of a struct value.
    pub fn field_of(&self, ty: &Ty, name: &str) -> Result<(Ty, usize), String> {
        let def = self.struct_def(ty).ok_or_else(|| err_not_a_struct(ty))?;
        let field = def
            .fields
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| err_no_field(name, &def.name))?;
        Ok((field.ty.clone(), field.offset))
    }

    pub fn field_value(&self, v: &Val, name: &str) -> Result<Val, String> {
        let (ty, offset) = self.field_of(&v.ty, name)?;
        v.try_part(ty, offset)
            .ok_or_else(|| err_field_outside(name, &v.ty))
    }

    // -- Types and conversions --------------------------------------------------------------

    /// `v` repeated to fill `ty` when `v` is a scalar, or `v` retyped when it already fits.
    fn broadcast(&self, v: &Val, ty: &Ty) -> Val {
        if v.ty.lanes() == ty.lanes() {
            return v.clone().retyped(ty.clone());
        }
        Val::owned(ty.clone(), v.origin.shared(), vec![v.lane(0); ty.lanes()])
    }

    /// The common type of two operands: equal kinds and equal shapes, or a scalar broadcast to
    /// the other's shape. GLSL ES has no implicit conversion between kinds.
    fn unify(&self, a: &Val, b: &Val) -> Result<(Val, Val, Ty), String> {
        if a.ty.kind() != b.ty.kind() {
            return Err(err_mismatched_operands(&a.ty, &b.ty));
        }
        let shape = if a.ty.same_shape(&b.ty) || b.ty.is_scalar() {
            a.ty.clone()
        } else if a.ty.is_scalar() {
            b.ty.clone()
        } else {
            return Err(err_mismatched_operands(&a.ty, &b.ty));
        };
        let ty = shape.with_kind(a.ty.kind());
        Ok((self.broadcast(a, &ty), self.broadcast(b, &ty), ty))
    }

    /// Requires `v` to already have type `ty`: GLSL ES has no implicit conversion in
    /// initializers, assignments, returns or call arguments.
    pub fn coerce(&self, v: &Val, ty: &Ty) -> Result<Val, String> {
        if v.ty == *ty {
            return Ok(v.clone());
        }
        Err(err_cannot_convert(&v.ty, ty))
    }

    /// `v` in `ty` for compound assignments and builtins that accept a scalar applied
    /// componentwise to a vector.
    fn coerce_broadcast(&self, v: &Val, ty: &Ty) -> Result<Val, String> {
        if v.ty == *ty {
            return Ok(v.clone());
        }
        let kind_ok = v.ty.kind() == ty.kind();
        if kind_ok && (v.ty.same_shape(ty) || (v.ty.is_scalar() && matches!(ty, Ty::Vec(..)))) {
            return Ok(self.broadcast(v, ty));
        }
        Err(err_cannot_convert(&v.ty, ty))
    }

    /// Explicit conversion between kinds, as in `float(b)`, `int(x)` or `bool(i)`.
    pub fn convert(&mut self, v: &Val, kind: Kind) -> Val {
        self.convert_typed(v, kind, false, false)
    }

    /// Explicit conversion, with signedness of the source and target integer types.
    pub fn convert_typed(
        &mut self,
        v: &Val,
        kind: Kind,
        from_unsigned: bool,
        to_unsigned: bool,
    ) -> Val {
        let ty = v.ty.with_kind(kind);
        let from_kind = v.ty.kind();
        let out = match (from_kind, kind) {
            (Kind::Float, Kind::Float) | (Kind::Int, Kind::Int) | (Kind::Bool, Kind::Bool) => {
                v.clone()
            }
            (Kind::Int, Kind::Float) => self
                .unary(v, |dst, src| Op::IntUn {
                    dst,
                    op: if from_unsigned {
                        IntUnOp::UintToFloat
                    } else {
                        IntUnOp::IntToFloat
                    },
                    src,
                })
                .retyped(ty),
            (Kind::Float, Kind::Int) => self
                .unary(v, |dst, src| Op::IntUn {
                    dst,
                    op: if to_unsigned {
                        IntUnOp::FloatToUint
                    } else {
                        IntUnOp::FloatToInt
                    },
                    src,
                })
                .retyped(ty),
            (Kind::Bool, Kind::Float) => {
                let one = self.const_f32(1.0).lane(0);
                self.emit_lanes(&ty, |dst, l| Op::And {
                    dst,
                    a: v.lane(l),
                    b: one,
                })
            }
            (Kind::Bool, Kind::Int) => self
                .unary(v, |dst, src| Op::IntUn {
                    dst,
                    op: IntUnOp::BoolToInt,
                    src,
                })
                .retyped(ty),
            (Kind::Float, Kind::Bool) => {
                let zero = self.const_f32(0.0).lane(0);
                self.emit_lanes(&ty, |dst, l| Op::Ne {
                    dst,
                    a: v.lane(l),
                    b: zero,
                })
            }
            (Kind::Int, Kind::Bool) => self
                .unary(v, |dst, src| Op::IntUn {
                    dst,
                    op: IntUnOp::IntToBool,
                    src,
                })
                .retyped(ty),
        };
        if let Some(bits) = self.const_bits_lanes(v) {
            let converted: Vec<u32> = bits
                .into_iter()
                .map(|b| match (from_kind, kind) {
                    (Kind::Int, Kind::Float) => int_un_bits(
                        if from_unsigned {
                            IntUnOp::UintToFloat
                        } else {
                            IntUnOp::IntToFloat
                        },
                        b,
                    ),
                    (Kind::Float, Kind::Int) => int_un_bits(
                        if to_unsigned {
                            IntUnOp::FloatToUint
                        } else {
                            IntUnOp::FloatToInt
                        },
                        b,
                    ),
                    (Kind::Bool, Kind::Float) => {
                        if b != 0 {
                            1.0f32.to_bits()
                        } else {
                            0
                        }
                    }
                    (Kind::Bool, Kind::Int) => int_un_bits(IntUnOp::BoolToInt, b),
                    (Kind::Float, Kind::Bool) => {
                        if f32::from_bits(b) != 0.0 {
                            u32::MAX
                        } else {
                            0
                        }
                    }
                    (Kind::Int, Kind::Bool) => int_un_bits(IntUnOp::IntToBool, b),
                    _ => b,
                })
                .collect();
            if out.lanes() != v.lanes() || out.lanes().iter().zip(v.lanes()).any(|(a, b)| a != b) {
                self.record_const_bits(&out, &converted);
            }
        }
        out
    }

    /// A type constructor: `vec3(x)`, `vec4(v.xy, 0.0, 1.0)`, `mat2(c, -s, s, c)`,
    /// `mat3(1.0)` (diagonal), `mat3(m4)` (upper-left block), `Light(a, b)` or `float[3](...)`.
    pub fn construct(&mut self, ty: &Ty, args: &[Val]) -> Result<Val, String> {
        self.construct_typed(ty, args, &[], false)
    }

    /// A type constructor with argument and result integer signedness tags.
    pub fn construct_typed(
        &mut self,
        ty: &Ty,
        args: &[Val],
        arg_unsigned: &[bool],
        dst_unsigned: bool,
    ) -> Result<Val, String> {
        match ty {
            Ty::Struct { .. } => return self.construct_struct(ty, args),
            Ty::Array { elem, len } => return self.construct_array(elem, *len, args),
            _ => {}
        }
        if matches!(ty, Ty::Mat { .. })
            && args.len() > 1
            && args.iter().any(|arg| matches!(arg.ty, Ty::Mat { .. }))
        {
            return Err(err_matrix_ctor_matrix_arg(ty));
        }
        let kind = ty.kind();
        if let [arg] = args {
            match (ty, &arg.ty) {
                (Ty::Mat { cols, rows }, Ty::Mat { .. }) => {
                    return Ok(self.resize_matrix(arg, *cols, *rows));
                }
                (Ty::Mat { cols, rows }, from) if from.is_scalar() => {
                    let from_unsigned = arg_unsigned.first().copied().unwrap_or(false);
                    let s = self
                        .convert_typed(arg, Kind::Float, from_unsigned, false)
                        .lane(0);
                    let zero = self.const_f32(0.0).lane(0);
                    let mut lanes = Vec::with_capacity((*cols as usize) * (*rows as usize));
                    for c in 0..*cols {
                        for r in 0..*rows {
                            lanes.push(if c == r { s } else { zero });
                        }
                    }
                    return Ok(Val::owned(ty.clone(), arg.origin.shared(), lanes));
                }
                (Ty::Vec(..), from) if from.is_scalar() => {
                    let from_unsigned = arg_unsigned.first().copied().unwrap_or(false);
                    let v = self.convert_typed(arg, kind, from_unsigned, dst_unsigned);
                    return Ok(self.broadcast(&v, ty));
                }
                _ => {}
            }
        }
        if args.is_empty() {
            return Err(err_ctor_no_args(ty));
        }
        let mut parts = Vec::with_capacity(args.len());
        let mut lanes = 0;
        for (index, arg) in args.iter().enumerate() {
            if lanes >= ty.lanes() {
                return Err(err_too_many_ctor_args(ty));
            }
            lanes += arg.ty.lanes();
            let from_unsigned = arg_unsigned.get(index).copied().unwrap_or(false);
            parts.push(self.convert_typed(arg, kind, from_unsigned, dst_unsigned));
        }
        if lanes < ty.lanes() {
            return Err(err_not_enough_ctor_data(ty));
        }
        self.join(ty, &parts)
    }

    fn construct_struct(&mut self, ty: &Ty, args: &[Val]) -> Result<Val, String> {
        let def = self.struct_def(ty).ok_or_else(err_unknown_struct)?;
        if args.len() != def.fields.len() {
            return Err(err_struct_field_count(
                &def.name,
                def.fields.len(),
                args.len(),
            ));
        }
        let mut parts = Vec::with_capacity(args.len());
        for (field, arg) in def.fields.iter().zip(args) {
            parts.push(
                self.coerce(arg, &field.ty)
                    .map_err(|e| format!("field '{}': {e}", field.name))?,
            );
        }
        self.join(ty, &parts)
    }

    fn construct_array(&mut self, elem: &Ty, len: u32, args: &[Val]) -> Result<Val, String> {
        let ty = Ty::array(elem.clone(), len);
        if args.is_empty() {
            return Ok(self.zero(&ty));
        }
        if let [arg] = args {
            if arg.ty.same_shape(&ty) {
                return Ok(arg.clone().retyped(ty));
            }
        }
        if args.len() as u32 != len {
            return Err(err_array_ctor_count(&ty, len, args.len()));
        }
        let mut parts = Vec::with_capacity(args.len());
        for arg in args {
            parts.push(self.coerce(arg, elem)?);
        }
        self.join(&ty, &parts)
    }

    fn resize_matrix(&mut self, m: &Val, cols: u8, rows: u8) -> Val {
        let (from_cols, from_rows) = match m.ty {
            Ty::Mat { cols, rows } => (cols, rows),
            _ => (rows, rows),
        };
        let (zero, one) = (self.const_f32(0.0).lane(0), self.const_f32(1.0).lane(0));
        let mut lanes = Vec::with_capacity((cols as usize) * (rows as usize));
        for c in 0..cols {
            for r in 0..rows {
                lanes.push(match (c < from_cols && r < from_rows, c == r) {
                    (true, _) => m.lane(c as usize * from_rows as usize + r as usize),
                    (false, true) => one,
                    (false, false) => zero,
                });
            }
        }
        Val::owned(Ty::mat(cols, rows), m.origin.shared(), lanes)
    }

    // -- Component access ------------------------------------------------------------------

    /// `.xyz`, `.rg`, `.stp`: picks components without ops.
    pub fn swizzle(&self, v: &Val, selector: &str) -> Result<Val, String> {
        let Ty::Vec(kind, n) = v.ty else {
            return Err(err_cannot_swizzle(&v.ty));
        };
        let picks = swizzle_indices(selector, n)?;
        let lanes: Vec<u16> = picks.iter().map(|&i| v.lane(i)).collect();
        Ok(Val::owned(
            Ty::Vec(kind, picks.len() as u8),
            v.origin.shared(),
            lanes,
        ))
    }

    /// `v[i]` (a component or array element) or `m[i]` (a column). A constant index costs
    /// nothing; a dynamic one is a single indexed load per element component when the scalars
    /// are a contiguous run, otherwise one compare and select per candidate element.
    pub fn index(&mut self, v: &Val, index: &Val) -> Result<Val, String> {
        let (count, elem) = element_shape(&v.ty)?;
        if let Some(i) = self.const_int(index) {
            if i < 0 || i as usize >= count {
                return Err(err_index_out_of_range(i, &v.ty));
            }
            let i = i as usize;
            let n = elem.lanes();
            return v
                .try_part(elem, i * n)
                .ok_or_else(|| err_index_out_of_range(i, &v.ty));
        }
        if let Some(out) = self.indexed_load(v, &elem, count, index) {
            return Ok(out);
        }
        let mut result = v
            .try_part(elem.clone(), 0)
            .ok_or_else(|| err_cannot_index(&v.ty))?;
        for k in 1..count {
            let is_k = self.is_index(index, k)?;
            let offset = k * elem.lanes();
            let element = v
                .try_part(elem.clone(), offset)
                .ok_or_else(|| err_index_out_of_range(k, &v.ty))?;
            result = self.select(&is_k, &element, &result)?;
        }
        Ok(result)
    }

    /// Lowers a dynamic element read of a uniform array to one `LoadUniformIndexed` per component
    /// when its slots are a contiguous run; the VM clamps the index to the last element. Local
    /// arrays keep the compare/select chain so the frontend's lowering of `k[i]` stays a `Select`
    /// (`glsl::tests::arrays_construct_index_and_length`).
    fn indexed_load(&mut self, v: &Val, elem: &Ty, count: usize, index: &Val) -> Option<Val> {
        if !index.ty.is_scalar() {
            return None;
        }
        let elem_lanes = elem.lanes();
        let stride = u8::try_from(elem_lanes).ok().filter(|&s| s > 0)?;
        let len = u16::try_from(count).ok().filter(|&l| l > 0)?;
        let base = self.uniform_base(v)?;
        let bases: Vec<u16> = (0..elem_lanes)
            .map(|c| base.checked_add(c as u16))
            .collect::<Option<_>>()?;
        let idx = index.lane(0);
        let out = self.alloc(elem);
        for (c, base) in bases.into_iter().enumerate() {
            self.push(Op::LoadUniformIndexed {
                dst: out.lane(c),
                base,
                idx,
                stride,
                len,
            });
        }
        Some(out)
    }

    /// The flat uniform offset of `v` when every lane is a distinct, consecutive uniform slot.
    fn uniform_base(&self, v: &Val) -> Option<u16> {
        let base = self.uniform_regs.get(&v.lane(0)).copied()?;
        for (i, &r) in v.lanes().iter().enumerate() {
            if self.uniform_regs.get(&r).copied()? != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    }

    fn is_index(&mut self, index: &Val, k: usize) -> Result<Val, String> {
        let k = self.const_i32(k as i32);
        self.compare(Cmp::Eq, index, &k)
    }

    // -- Places (assignment targets) ---------------------------------------------------------

    pub fn place(&self, binding: Binding, name: &str) -> Result<Place, String> {
        if !binding.mutable {
            return Err(err_read_only(name));
        }
        let root = binding.value();
        Ok(Place {
            ty: root.ty.clone(),
            root,
            steps: Vec::new(),
            depth: binding.depth,
        })
    }

    /// A place over registers the frontend owns, such as an inlined function's return slot.
    /// Stores to it keep inactive lanes inside any branch or loop.
    pub fn place_of(&self, v: &Val) -> Place {
        Place {
            root: v.clone(),
            steps: Vec::new(),
            ty: v.ty.clone(),
            depth: 0,
        }
    }

    pub fn place_swizzle(&self, place: &Place, selector: &str) -> Result<Place, String> {
        if place.steps.is_empty() {
            let target = self.swizzle(&place.root, selector)?;
            let lanes = target.lanes();
            if (1..lanes.len()).any(|i| lanes[..i].contains(&lanes[i])) {
                return Err(err_repeated_swizzle(selector));
            }
            return Ok(Place {
                ty: target.ty.clone(),
                root: target,
                steps: Vec::new(),
                depth: place.depth,
            });
        }
        let Ty::Vec(kind, n) = place.ty else {
            return Err(err_cannot_swizzle(&place.ty));
        };
        let picks = swizzle_indices(selector, n)?;
        if (1..picks.len()).any(|i| picks[..i].contains(&picks[i])) {
            return Err(err_repeated_swizzle(selector));
        }
        let ty = Ty::Vec(kind, picks.len() as u8);
        let mut steps = place.steps.clone();
        steps.push(PlaceStep::Swizzle {
            picks,
            ty: ty.clone(),
        });
        Ok(Place {
            root: place.root.clone(),
            steps,
            ty,
            depth: place.depth,
        })
    }

    pub fn place_field(&self, place: &Place, name: &str) -> Result<Place, String> {
        if place.steps.is_empty() {
            let (ty, offset) = self.field_of(&place.root.ty, name)?;
            let target = place
                .root
                .try_part(ty.clone(), offset)
                .ok_or_else(|| err_field_outside(name, &place.root.ty))?;
            return Ok(Place {
                ty,
                root: target,
                steps: Vec::new(),
                depth: place.depth,
            });
        }
        let (ty, offset) = self.field_of(&place.ty, name)?;
        let mut steps = place.steps.clone();
        steps.push(PlaceStep::Part {
            offset,
            ty: ty.clone(),
        });
        Ok(Place {
            root: place.root.clone(),
            steps,
            ty,
            depth: place.depth,
        })
    }

    pub fn place_index(&mut self, place: &Place, index: &Val) -> Result<Place, String> {
        let (count, elem) = element_shape(&place.ty)?;
        match self.const_int(index) {
            Some(i) if i >= 0 && (i as usize) < count => {
                let offset = i as usize * elem.lanes();
                if place.steps.is_empty() {
                    let target = place
                        .root
                        .try_part(elem.clone(), offset)
                        .ok_or_else(|| err_index_out_of_range(i, &place.root.ty))?;
                    return Ok(Place {
                        ty: target.ty.clone(),
                        root: target,
                        steps: Vec::new(),
                        depth: place.depth,
                    });
                }
                let mut steps = place.steps.clone();
                steps.push(PlaceStep::Part {
                    offset,
                    ty: elem.clone(),
                });
                Ok(Place {
                    root: place.root.clone(),
                    steps,
                    ty: elem,
                    depth: place.depth,
                })
            }
            Some(i) => Err(err_index_out_of_range(i, &place.ty)),
            None => {
                let mut steps = place.steps.clone();
                steps.push(PlaceStep::Index(index.clone()));
                Ok(Place {
                    root: place.root.clone(),
                    steps,
                    ty: elem,
                    depth: place.depth,
                })
            }
        }
    }

    pub fn load(&mut self, place: &Place) -> Result<Val, String> {
        let base = Val {
            origin: Origin::Var,
            ..place.root.clone()
        };
        self.load_steps(&base, &place.steps)
    }

    fn load_steps(&mut self, base: &Val, steps: &[PlaceStep]) -> Result<Val, String> {
        let mut cur = base.clone();
        for step in steps {
            cur = match step {
                PlaceStep::Part { offset, ty } => cur
                    .try_part(ty.clone(), *offset)
                    .ok_or_else(|| err_index_out_of_range(*offset, &cur.ty))?,
                PlaceStep::Index(index) => self.index(&cur, index)?,
                PlaceStep::Swizzle { picks, ty } => {
                    let lanes: Vec<u16> = picks.iter().map(|&i| cur.lane(i)).collect();
                    Val::owned(ty.clone(), cur.origin.shared(), lanes)
                }
            };
        }
        Ok(cur)
    }

    /// `place = rhs`, keeping inactive lanes when masked.
    pub fn store(&mut self, place: &Place, rhs: &Val) -> Result<(), String> {
        let rhs = self.coerce(rhs, &place.ty())?;
        self.store_steps(&place.root, &place.steps, &rhs, place.depth)
    }

    fn store_steps(
        &mut self,
        base: &Val,
        steps: &[PlaceStep],
        rhs: &Val,
        depth: usize,
    ) -> Result<(), String> {
        let Some((step, rest)) = steps.split_first() else {
            self.assign_lanes(base.lanes(), rhs, depth);
            return Ok(());
        };
        match step {
            PlaceStep::Part { offset, ty } => {
                let sub = base
                    .try_part(ty.clone(), *offset)
                    .ok_or_else(|| err_index_out_of_range(*offset, &base.ty))?;
                self.store_steps(&sub, rest, rhs, depth)
            }
            PlaceStep::Swizzle { picks, .. } => {
                for (k, &pick) in picks.iter().enumerate() {
                    let dst = base.lane(pick);
                    let src = rhs.lane(k);
                    if src != dst {
                        let mov = self.mov(dst, src, depth);
                        self.push(mov);
                    }
                }
                Ok(())
            }
            PlaceStep::Index(index) => {
                let (count, elem) = element_shape(&base.ty)?;
                for k in 0..count {
                    let elem_val = base
                        .try_part(elem.clone(), k * elem.lanes())
                        .ok_or_else(|| err_index_out_of_range(k, &base.ty))?;
                    let old = self.load_steps(&elem_val, rest)?;
                    let is_k = self.is_index(index, k)?;
                    let new = self.select(&is_k, rhs, &old)?;
                    self.store_steps(&elem_val, rest, &new, depth)?;
                }
                Ok(())
            }
        }
    }

    /// `place op= rhs`. Componentwise forms emit each lane's op right before its store, so the
    /// optimizer can fuse the pair into one masked op.
    pub fn compound_assign(
        &mut self,
        place: &Place,
        op: Arith,
        rhs: &Val,
        unsigned: bool,
    ) -> Result<(), String> {
        let current = self.load(place)?;
        let componentwise = place.steps.is_empty()
            && current.ty.kind() != Kind::Bool
            && current.ty.kind() != Kind::Int
            && !(op == Arith::Mul
                && matches!(
                    (&current.ty, &rhs.ty),
                    (Ty::Mat { .. }, _) | (_, Ty::Mat { .. })
                ));
        if !componentwise {
            let value = self.arith_int(op, &current, rhs, unsigned)?;
            return self.store(place, &value);
        }
        let rhs = if matches!(current.ty, Ty::Mat { .. }) && rhs.ty == Ty::FLOAT {
            self.broadcast(rhs, &current.ty)
        } else {
            self.coerce_broadcast(rhs, &current.ty)?
        };
        for l in 0..current.ty.lanes() {
            let dst = current.lane(l);
            let tmp = self.alloc_reg();
            self.push(arith_op(op)(tmp, dst, rhs.lane(l)));
            let mov = self.mov(dst, tmp, place.depth);
            self.push(mov);
        }
        Ok(())
    }

    /// A store to a variable declared at mask depth `depth`. It keeps inactive lanes only when
    /// a branch, loop or gate opened since the declaration: otherwise every lane inactive now
    /// was inactive at the declaration and stays so until the variable goes out of scope, so
    /// nothing reads its value in those lanes.
    fn mov(&self, dst: u16, src: u16, depth: usize) -> Op {
        if self.mask_depth > depth {
            Op::MaskedMov { dst, src }
        } else {
            Op::Mov { dst, src }
        }
    }

    fn assign_lanes(&mut self, dst: &[u16], rhs: &Val, depth: usize) {
        // A component read after an earlier component of the same store overwrote it
        // (`v.xy = v.yx`) needs the right-hand side copied first.
        let clobbered = (0..dst.len()).any(|i| dst[..i].contains(&rhs.lane(i)));
        let copied = clobbered.then(|| self.copy(rhs));
        let rhs = copied.as_ref().unwrap_or(rhs);
        for (i, &d) in dst.iter().enumerate() {
            let src = rhs.lane(i);
            if src != d {
                let mov = self.mov(d, src, depth);
                self.push(mov);
            }
        }
    }

    /// Writes `value` to a boolean flag register for the active lanes.
    pub fn set_flag(&mut self, flag: u16, value: bool) {
        let v = self.const_bool(value).lane(0);
        let mov = self.mov(flag, v, 0);
        self.push(mov);
    }

    pub fn flag_val(&self, flag: u16) -> Val {
        Val::new(Ty::BOOL, Origin::Var, &[flag])
    }

    /// A float value backed by one existing register, for scalar math on a single lane.
    pub fn scalar_at(&self, reg: u16) -> Val {
        Val::new(Ty::FLOAT, Origin::Var, &[reg])
    }

    /// A new boolean flag register, `initial` in every lane.
    pub fn new_flag(&mut self, initial: bool) -> u16 {
        let v = self.const_bool(initial).lane(0);
        let flag = self.alloc_reg();
        self.push(Op::Mov { dst: flag, src: v });
        flag
    }

    /// Re-arms a loop's `continue` flag for the active lanes. A masked write is not a plain
    /// copy, so the optimizer cannot fold it into the flag's constant initialization.
    pub fn rearm_flag(&mut self, flag: u16) {
        let v = self.const_bool(true).lane(0);
        self.push(Op::MaskedMov { dst: flag, src: v });
    }

    // -- Operators --------------------------------------------------------------------------

    pub fn unary(&mut self, v: &Val, op: impl Fn(u16, u16) -> Op) -> Val {
        self.emit_lanes(&v.ty, |dst, l| op(dst, v.lane(l)))
    }

    /// A componentwise binary op whose result has the operands' common type.
    pub fn zip(
        &mut self,
        a: &Val,
        b: &Val,
        op: impl Fn(u16, u16, u16) -> Op,
    ) -> Result<Val, String> {
        let (a, b, ty) = self.unify(a, b)?;
        Ok(self.emit_lanes(&ty, |dst, l| op(dst, a.lane(l), b.lane(l))))
    }

    pub fn neg(&mut self, v: &Val) -> Result<Val, String> {
        if v.ty.kind() == Kind::Bool {
            return Err(err_negate_bool());
        }
        if matches!(v.ty, Ty::Struct { .. } | Ty::Array { .. }) {
            return Err(err_negate_aggregate(&v.ty));
        }
        if v.ty.kind() == Kind::Int {
            let out = self.unary(v, |dst, src| Op::IntUn {
                dst,
                op: IntUnOp::Neg,
                src,
            });
            if let Some(bits) = self.const_bits_lanes(v) {
                let negated: Vec<u32> = bits
                    .iter()
                    .map(|&b| (b as i32).wrapping_neg() as u32)
                    .collect();
                self.record_const_bits(&out, &negated);
            }
            return Ok(out);
        }
        let out = self.unary(v, |dst, src| Op::Neg { dst, src });
        if let Some(vals) = self.const_lanes(v) {
            let negated: Vec<f32> = vals.iter().map(|&val| -val).collect();
            self.record_const_lanes(&out, &negated);
        }
        Ok(out)
    }

    /// Records constant results of elementary integer/float arithmetic so later compile-time
    /// checks (array sizes, texture offsets) see folded expressions.
    fn record_arith_consts(&mut self, op: Arith, a: &Val, b: &Val, out: &Val, int_kind: bool) {
        let (Some(av), Some(bv)) = (self.const_lanes(a), self.const_lanes(b)) else {
            return;
        };
        let len = out.lanes().len();
        let mut vals = Vec::with_capacity(len);
        for i in 0..len {
            let (x, y) = (av[i % av.len()], bv[i % bv.len()]);
            let v = match op {
                Arith::Add => x + y,
                Arith::Sub => x - y,
                Arith::Mul => x * y,
                Arith::Div => {
                    if y == 0.0 {
                        return;
                    }
                    if int_kind {
                        (x / y).trunc()
                    } else {
                        x / y
                    }
                }
                Arith::Rem => {
                    if y == 0.0 {
                        return;
                    }
                    if int_kind {
                        x - (x / y).trunc() * y
                    } else {
                        x % y
                    }
                }
            };
            vals.push(v);
        }
        self.record_const_lanes(out, &vals);
    }

    pub fn arith(&mut self, op: Arith, a: &Val, b: &Val) -> Result<Val, String> {
        self.arith_int(op, a, b, false)
    }

    /// Elementwise arithmetic; integer operands use raw two's-complement lanes.
    pub fn arith_int(
        &mut self,
        op: Arith,
        a: &Val,
        b: &Val,
        unsigned: bool,
    ) -> Result<Val, String> {
        if a.ty.kind() == Kind::Bool || b.ty.kind() == Kind::Bool {
            return Err(err_arith_numbers(&a.ty, &b.ty));
        }
        if op == Arith::Mul {
            match (&a.ty, &b.ty) {
                (Ty::Mat { cols: n, rows: m }, Ty::Mat { cols: n2, rows: m2 }) => {
                    if n == m2 {
                        return self.mat_mul(a, b, *n, *m, *n2);
                    }
                    return Err(err_matrix_mul(&a.ty, &b.ty));
                }
                (Ty::Mat { cols: n, rows: m }, Ty::Vec(_, k)) if k == n => {
                    return Ok(self.mat_vec(a, b, *n, *m))
                }
                (Ty::Vec(_, k), Ty::Mat { cols: n, rows: m }) if k == m => {
                    return self.vec_mat(a, b, *n, *m)
                }
                _ => {}
            }
        }
        if a.ty.kind() == Kind::Int && b.ty.kind() == Kind::Int {
            let (a, b, ty) = self.unify(a, b)?;
            let int_op = match op {
                Arith::Add => IntBinOp::Add,
                Arith::Sub => IntBinOp::Sub,
                Arith::Mul => IntBinOp::Mul,
                Arith::Div => {
                    if unsigned {
                        IntBinOp::DivU
                    } else {
                        IntBinOp::DivS
                    }
                }
                Arith::Rem => {
                    if unsigned {
                        IntBinOp::RemU
                    } else {
                        IntBinOp::RemS
                    }
                }
            };
            let out = self.emit_lanes(&ty, |dst, l| Op::IntBin {
                dst,
                op: int_op,
                a: a.lane(l),
                b: b.lane(l),
            });
            if let (Some(av), Some(bv)) = (self.const_bits_lanes(&a), self.const_bits_lanes(&b)) {
                if !av.is_empty() && !bv.is_empty() {
                    let mut vals = Vec::with_capacity(out.lanes().len());
                    for i in 0..out.lanes().len() {
                        let x = av[i % av.len()];
                        let y = bv[i % bv.len()];
                        vals.push(int_bin_bits(int_op, x, y));
                    }
                    self.record_const_bits(&out, &vals);
                }
            }
            return Ok(out);
        }
        let v = self.zip(a, b, arith_op(op))?;
        self.record_arith_consts(op, a, b, &v, false);
        Ok(v)
    }

    /// Componentwise comparison; the result is a boolean of the operands' shape.
    pub fn compare(&mut self, cmp: Cmp, a: &Val, b: &Val) -> Result<Val, String> {
        self.compare_int(cmp, a, b, false)
    }

    /// Componentwise comparison with unsigned ordering for integer operands.
    pub fn compare_int(
        &mut self,
        cmp: Cmp,
        a: &Val,
        b: &Val,
        unsigned: bool,
    ) -> Result<Val, String> {
        if a.ty.kind() == Kind::Bool && b.ty.kind() == Kind::Bool {
            // Masks of `true` are NaN bit patterns, so float equality cannot compare them.
            return match cmp {
                Cmp::Eq => {
                    let nb = self.not(b)?;
                    self.select(a, b, &nb)
                }
                Cmp::Ne => {
                    let nb = self.not(b)?;
                    self.select(a, &nb, b)
                }
                _ => Err(err_bools_unordered()),
            };
        }
        if a.ty.kind() == Kind::Int && b.ty.kind() == Kind::Int {
            let (a, b, ty) = self.unify(a, b)?;
            let int_op = match cmp {
                Cmp::Eq => IntBinOp::Eq,
                Cmp::Ne => IntBinOp::Ne,
                Cmp::Lt => {
                    if unsigned {
                        IntBinOp::LtU
                    } else {
                        IntBinOp::LtS
                    }
                }
                Cmp::Le => {
                    if unsigned {
                        IntBinOp::LeU
                    } else {
                        IntBinOp::LeS
                    }
                }
                Cmp::Gt => {
                    if unsigned {
                        IntBinOp::GtU
                    } else {
                        IntBinOp::GtS
                    }
                }
                Cmp::Ge => {
                    if unsigned {
                        IntBinOp::GeU
                    } else {
                        IntBinOp::GeS
                    }
                }
            };
            let out = self.emit_lanes(&ty.with_kind(Kind::Bool), |dst, l| Op::IntBin {
                dst,
                op: int_op,
                a: a.lane(l),
                b: b.lane(l),
            });
            if let (Some(av), Some(bv)) = (self.const_bits_lanes(&a), self.const_bits_lanes(&b)) {
                if !av.is_empty() && !bv.is_empty() {
                    let mut vals = Vec::with_capacity(out.lanes().len());
                    for i in 0..out.lanes().len() {
                        let x = av[i % av.len()];
                        let y = bv[i % bv.len()];
                        vals.push(int_bin_bits(int_op, x, y));
                    }
                    self.record_const_bits(&out, &vals);
                }
            }
            return Ok(out);
        }
        let op: fn(u16, u16, u16) -> Op = match cmp {
            Cmp::Lt => |dst, a, b| Op::Lt { dst, a, b },
            Cmp::Le => |dst, a, b| Op::Le { dst, a, b },
            Cmp::Gt => |dst, a, b| Op::Gt { dst, a, b },
            Cmp::Ge => |dst, a, b| Op::Ge { dst, a, b },
            Cmp::Eq => |dst, a, b| Op::Eq { dst, a, b },
            Cmp::Ne => |dst, a, b| Op::Ne { dst, a, b },
        };
        let (a, b, ty) = self.unify(a, b)?;
        let out = self.emit_lanes(&ty.with_kind(Kind::Bool), |dst, l| {
            op(dst, a.lane(l), b.lane(l))
        });
        if let (Some(av), Some(bv)) = (self.const_lanes(&a), self.const_lanes(&b)) {
            let mut vals = Vec::with_capacity(out.lanes().len());
            for i in 0..out.lanes().len() {
                let (x, y) = (av[i % av.len()], bv[i % bv.len()]);
                let holds = match cmp {
                    Cmp::Lt => x < y,
                    Cmp::Le => x <= y,
                    Cmp::Gt => x > y,
                    Cmp::Ge => x >= y,
                    Cmp::Eq => x == y,
                    Cmp::Ne => x != y,
                };
                vals.push(if holds { 1.0 } else { 0.0 });
            }
            self.record_const_lanes(&out, &vals);
        }
        Ok(out)
    }

    pub fn and(&mut self, a: &Val, b: &Val) -> Result<Val, String> {
        self.logic(a, b, true, |dst, a, b| Op::And { dst, a, b })
    }

    pub fn or(&mut self, a: &Val, b: &Val) -> Result<Val, String> {
        self.logic(a, b, false, |dst, a, b| Op::Or { dst, a, b })
    }

    fn logic(
        &mut self,
        a: &Val,
        b: &Val,
        is_and: bool,
        op: fn(u16, u16, u16) -> Op,
    ) -> Result<Val, String> {
        if a.ty.kind() != Kind::Bool || b.ty.kind() != Kind::Bool {
            return Err(err_logic_bools(&a.ty, &b.ty));
        }
        let (a, b, ty) = self.unify(a, b)?;
        let out = self.emit_lanes(&ty, |dst, l| op(dst, a.lane(l), b.lane(l)));
        if let (Some(av), Some(bv)) = (self.const_lanes(&a), self.const_lanes(&b)) {
            let mut vals = Vec::with_capacity(out.lanes().len());
            for i in 0..out.lanes().len() {
                let x = av[i % av.len()] != 0.0;
                let y = bv[i % bv.len()] != 0.0;
                let value = if is_and { x && y } else { x || y };
                vals.push(if value { 1.0 } else { 0.0 });
            }
            self.record_const_lanes(&out, &vals);
        }
        Ok(out)
    }

    pub fn not(&mut self, v: &Val) -> Result<Val, String> {
        if v.ty.kind() != Kind::Bool {
            return Err(err_not_bool(&v.ty));
        }
        let out = self.unary(v, |dst, src| Op::Not { dst, src });
        if let Some(values) = self.const_lanes(v) {
            let vals: Vec<f32> = values
                .iter()
                .map(|&x| if x != 0.0 { 0.0 } else { 1.0 })
                .collect();
            self.record_const_lanes(&out, &vals);
        }
        Ok(out)
    }

    /// `cond ? t : f` per component; a scalar condition applies to every component.
    pub fn select(&mut self, cond: &Val, t: &Val, f: &Val) -> Result<Val, String> {
        if cond.ty.kind() != Kind::Bool {
            return Err(err_condition_bool(&cond.ty));
        }
        let (t, f, ty) = self.unify(t, f)?;
        if !cond.ty.is_scalar() && cond.ty.lanes() != ty.lanes() {
            return Err(err_condition_match(&cond.ty, &ty));
        }
        let cond = self.broadcast(cond, &ty);
        let out = self.emit_lanes(&ty, |dst, l| Op::Select {
            dst,
            cond: cond.lane(l),
            t: t.lane(l),
            f: f.lane(l),
        });
        if let (Some(cv), Some(tv), Some(fv)) = (
            self.const_bits_lanes(&cond),
            self.const_bits_lanes(&t),
            self.const_bits_lanes(&f),
        ) {
            let mut vals = Vec::with_capacity(out.lanes().len());
            for i in 0..out.lanes().len() {
                let c = cv[i % cv.len()];
                let value = if c != 0 {
                    tv[i % tv.len()]
                } else {
                    fv[i % fv.len()]
                };
                vals.push(value);
            }
            self.record_const_bits(&out, &vals);
        }
        Ok(out)
    }

    /// A scalar bool condition as a lane mask; GLSL ES requires a `bool`, not a number.
    pub fn truth(&self, v: &Val) -> Result<u16, String> {
        if !v.ty.is_scalar() {
            return Err(err_condition_scalar(&v.ty));
        }
        if v.ty.kind() != Kind::Bool {
            return Err(err_condition_bool(&v.ty));
        }
        Ok(v.lane(0))
    }

    /// A bitwise integer op over raw 32-bit integer lanes.
    pub fn bitwise(&mut self, op: BitOp, a: &Val, b: &Val) -> Result<Val, String> {
        if a.ty.kind() != Kind::Int || b.ty.kind() != Kind::Int {
            return Err(err_bitwise_ints(&a.ty, &b.ty));
        }
        let (a_unified, b_unified, ty) = self.unify(a, b)?;
        let out = self.emit_lanes(&ty, |dst, l| Op::BitBin {
            op,
            dst,
            a: a_unified.lane(l),
            b: b_unified.lane(l),
        });
        if let (Some(av), Some(bv)) = (
            self.const_bits_lanes(&a_unified),
            self.const_bits_lanes(&b_unified),
        ) {
            if !av.is_empty() && !bv.is_empty() {
                let mut vals = Vec::with_capacity(out.lanes().len());
                for i in 0..out.lanes().len() {
                    let x = av[i % av.len()];
                    let y = bv[i % bv.len()];
                    vals.push(bit_bin_bits(op, x, y));
                }
                self.record_const_bits(&out, &vals);
            }
        }
        Ok(out)
    }

    // -- Vector and matrix math -------------------------------------------------------------

    pub fn dot(&mut self, a: &Val, b: &Val) -> Result<Val, String> {
        let (a, b, ty) = self.unify(a, b)?;
        if let (Ty::Vec(Kind::Float, 3), Some(ab), Some(bb)) = (&ty, a.base(), b.base()) {
            return Ok(self.emit_lanes(&Ty::FLOAT, |dst, _| Op::Dot3 { dst, a: ab, b: bb }));
        }
        let mut acc = self.emit_lanes(&Ty::FLOAT, |dst, _| Op::Mul {
            dst,
            a: a.lane(0),
            b: b.lane(0),
        });
        for l in 1..ty.lanes() {
            let c = acc.lane(0);
            acc = self.emit_lanes(&Ty::FLOAT, |dst, _| Op::MulAdd {
                dst,
                a: a.lane(l),
                b: b.lane(l),
                c,
            });
        }
        Ok(acc.retyped(Ty::Vec(ty.kind(), 1)))
    }

    pub fn column(&self, m: &Val, j: u8) -> Val {
        match m.ty {
            Ty::Mat { rows, .. } => m.part(Ty::vec(rows), (j * rows) as usize),
            _ => m.clone(),
        }
    }

    /// Accumulates column by column, so each step is a run of consecutive `Mul`/`MulAdd` that
    /// the optimizer fuses into one vector op.
    fn mat_vec(&mut self, m: &Val, v: &Val, cols: u8, rows: u8) -> Val {
        let (cols, rows) = (cols as usize, rows as usize);
        let mut acc = self.emit_lanes(&Ty::vec(rows as u8), |dst, i| Op::Mul {
            dst,
            a: m.lane(i),
            b: v.lane(0),
        });
        for j in 1..cols {
            let prev = acc;
            acc = self.emit_lanes(&Ty::vec(rows as u8), |dst, i| Op::MulAdd {
                dst,
                a: m.lane(j * rows + i),
                b: v.lane(j),
                c: prev.lane(i),
            });
        }
        acc
    }

    fn vec_mat(&mut self, v: &Val, m: &Val, cols: u8, _rows: u8) -> Result<Val, String> {
        let mut out = Vec::with_capacity(cols as usize);
        for j in 0..cols {
            let col = self.column(m, j);
            out.push(self.dot(v, &col)?);
        }
        self.join(&Ty::vec(cols), &out)
    }

    fn mat_mul(
        &mut self,
        a: &Val,
        b: &Val,
        a_cols: u8,
        a_rows: u8,
        b_cols: u8,
    ) -> Result<Val, String> {
        let mut out = Vec::with_capacity(b_cols as usize);
        for j in 0..b_cols {
            let col = self.column(b, j);
            out.push(self.mat_vec(a, &col, a_cols, a_rows));
        }
        self.join(&Ty::mat(b_cols, a_rows), &out)
    }

    pub fn transpose(&self, m: &Val) -> Result<Val, String> {
        let Ty::Mat { cols, rows } = m.ty else {
            return Err(err_transpose_matrix(&m.ty));
        };
        let (cols, rows) = (cols as usize, rows as usize);
        let lanes: Vec<u16> = (0..cols * rows)
            .map(|i| m.lane((i % cols) * rows + i / cols))
            .collect();
        Ok(Val::owned(
            Ty::mat(rows as u8, cols as u8),
            m.origin.shared(),
            lanes,
        ))
    }
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

// -- Control flow ---------------------------------------------------------------------------

impl Builder {
    /// Runs the following ops only for lanes where `cond` holds, skipping them when none does.
    pub fn begin_if(&mut self, cond: u16) -> Branch {
        let push_at = self.ops.len();
        self.push(Op::MaskPush { cond, skip: 0 });
        self.mask_depth += 1;
        Branch {
            push_at,
            else_at: None,
        }
    }

    pub fn begin_else(&mut self, branch: &mut Branch) {
        let else_at = self.ops.len();
        if let Some(Op::MaskPush { skip, .. }) = self.ops.get_mut(branch.push_at) {
            *skip = else_at as u32;
        }
        self.push(Op::MaskElse { skip: 0 });
        branch.else_at = Some(else_at);
    }

    pub fn reg_mark(&self) -> usize {
        self.next_reg
    }

    pub fn end_if(&mut self, branch: Branch) {
        let pop_at = self.ops.len() as u32;
        match branch.else_at {
            Some(at) => {
                if let Some(Op::MaskElse { skip }) = self.ops.get_mut(at) {
                    *skip = pop_at;
                }
            }
            None => {
                if let Some(Op::MaskPush { skip, .. }) = self.ops.get_mut(branch.push_at) {
                    *skip = pop_at;
                }
            }
        }
        self.push(Op::MaskPop);
        self.mask_depth = self.mask_depth.saturating_sub(1);
    }

    /// Closes a loop-condition gate, dropping `MaskPush`/`MaskPop` when every op inside the gate
    /// is pure unmasked ALU writing only fresh registers allocated at or after `reg_before`.
    /// Side-effecting conditions (`while (i++ < N)`) still write an older register via a masked op
    /// and therefore keep the gate.
    pub fn end_if_elide_if_pure(&mut self, branch: Branch, reg_before: usize) {
        if branch.else_at.is_none()
            && self
                .ops
                .get(branch.push_at + 1..)
                .is_some_and(|body| body.iter().all(|op| is_pure_fresh_cond_op(op, reg_before)))
        {
            self.ops.remove(branch.push_at);
            self.mask_depth = self.mask_depth.saturating_sub(1);
            return;
        }
        self.end_if(branch);
    }

    /// Marks the top of a loop; the condition ops that follow re-run every iteration.
    pub fn loop_top(&mut self) -> u32 {
        self.ops.len() as u32
    }

    /// Enters the loop body for lanes where `cond` holds. Without a condition the body repeats
    /// until every lane returns or the VM's iteration cap.
    pub fn begin_loop(&mut self, start: u32, cond: Option<u16>) -> Loop {
        let test_at = cond.map(|cond| {
            self.push(Op::LoopPush { cond, exit: 0 });
            self.ops.len().saturating_sub(1)
        });
        // Without a test, every iteration runs the lanes active before the loop.
        self.mask_depth += usize::from(test_at.is_some());
        Loop { start, test_at }
    }

    pub fn end_loop(&mut self, l: Loop) {
        match l.test_at {
            Some(at) => {
                self.push(Op::LoopEnd { target: l.start });
                let exit = self.ops.len() as u32;
                if let Some(Op::LoopPush { exit: e, .. }) = self.ops.get_mut(at) {
                    *e = exit;
                }
                self.mask_depth = self.mask_depth.saturating_sub(1);
            }
            None => self.push(Op::Jump { target: l.start }),
        }
    }

    /// Writes the fragment color and retires the active lanes.
    pub fn return_vec4(&mut self, v: &Val) -> Result<(), String> {
        let v = self.coerce(v, &Ty::vec(4))?;
        let src = self.contiguous(&v).lane(0);
        self.push(Op::ReturnVec4 { src });
        Ok(())
    }

    /// Retires the active lanes as discarded.
    pub fn discard(&mut self) {
        self.push(Op::Discard);
    }
}

/// True when `op` is a pure unmasked op that only writes fresh registers `>= reg_before`, so
/// evaluating it unconditionally before `And(cond, loop_flag)` cannot observe or mutate any outer
/// state.
fn is_pure_fresh_cond_op(op: &Op, reg_before: usize) -> bool {
    let dst = match *op {
        Op::Mov { dst, .. }
        | Op::LoadConst { dst, .. }
        | Op::Add { dst, .. }
        | Op::Sub { dst, .. }
        | Op::Mul { dst, .. }
        | Op::MulAdd { dst, .. }
        | Op::Div { dst, .. }
        | Op::Neg { dst, .. }
        | Op::Min { dst, .. }
        | Op::Max { dst, .. }
        | Op::Clamp { dst, .. }
        | Op::Abs { dst, .. }
        | Op::Sqrt { dst, .. }
        | Op::Rsqrt { dst, .. }
        | Op::Floor { dst, .. }
        | Op::Fract { dst, .. }
        | Op::Lt { dst, .. }
        | Op::Le { dst, .. }
        | Op::Gt { dst, .. }
        | Op::Ge { dst, .. }
        | Op::Eq { dst, .. }
        | Op::Ne { dst, .. }
        | Op::And { dst, .. }
        | Op::Or { dst, .. }
        | Op::Not { dst, .. }
        | Op::Select { dst, .. }
        | Op::IntBin { dst, .. }
        | Op::IntUn { dst, .. }
        | Op::BitBin { dst, .. }
        | Op::BitUn { dst, .. }
        | Op::Dot3 { dst, .. }
        | Op::Cross3 { dst, .. }
        | Op::Norm3 { dst, .. }
        | Op::VecMov { dst, .. }
        | Op::VecBin { dst, .. }
        | Op::VecBinS { dst, .. }
        | Op::VecUn { dst, .. }
        | Op::VecFmaddS { dst, .. }
        | Op::VecFmadd { dst, .. }
        | Op::VecFmsubS { dst, .. }
        | Op::VecSelect { dst, .. } => dst,
        _ => return false,
    };
    usize::from(dst) >= reg_before
}

/// Evaluates one raw 32-bit `IntBinOp` exactly as the VM lanes do.
pub(crate) fn int_bin_bits(op: IntBinOp, x: u32, y: u32) -> u32 {
    let (sx, sy) = (x as i32, y as i32);
    match op {
        IntBinOp::Add => sx.wrapping_add(sy) as u32,
        IntBinOp::Sub => sx.wrapping_sub(sy) as u32,
        IntBinOp::Mul => sx.wrapping_mul(sy) as u32,
        IntBinOp::DivS => {
            if sy == 0 {
                0
            } else if sx == i32::MIN && sy == -1 {
                i32::MIN as u32
            } else {
                sx.wrapping_div(sy) as u32
            }
        }
        IntBinOp::DivU => x.checked_div(y).unwrap_or(0),
        IntBinOp::RemS => {
            if sy == 0 {
                0
            } else {
                sx.wrapping_rem(sy) as u32
            }
        }
        IntBinOp::RemU => x.checked_rem(y).unwrap_or(0),
        IntBinOp::MinS => sx.min(sy) as u32,
        IntBinOp::MaxS => sx.max(sy) as u32,
        IntBinOp::MinU => x.min(y),
        IntBinOp::MaxU => x.max(y),
        IntBinOp::Eq => u32::from(x == y).wrapping_neg(),
        IntBinOp::Ne => u32::from(x != y).wrapping_neg(),
        IntBinOp::LtS => u32::from(sx < sy).wrapping_neg(),
        IntBinOp::LeS => u32::from(sx <= sy).wrapping_neg(),
        IntBinOp::GtS => u32::from(sx > sy).wrapping_neg(),
        IntBinOp::GeS => u32::from(sx >= sy).wrapping_neg(),
        IntBinOp::LtU => u32::from(x < y).wrapping_neg(),
        IntBinOp::LeU => u32::from(x <= y).wrapping_neg(),
        IntBinOp::GtU => u32::from(x > y).wrapping_neg(),
        IntBinOp::GeU => u32::from(x >= y).wrapping_neg(),
    }
}

/// Evaluates one raw 32-bit `IntUnOp` exactly as the VM lanes do.
pub(crate) fn int_un_bits(op: IntUnOp, x: u32) -> u32 {
    let sx = x as i32;
    match op {
        IntUnOp::Neg => sx.wrapping_neg() as u32,
        IntUnOp::AbsS => sx.wrapping_abs() as u32,
        IntUnOp::SignS => {
            if sx > 0 {
                1
            } else if sx < 0 {
                u32::MAX
            } else {
                0
            }
        }
        IntUnOp::BitNot => !x,
        IntUnOp::IntToFloat => (sx as f32).to_bits(),
        IntUnOp::UintToFloat => (x as f32).to_bits(),
        IntUnOp::FloatToInt => (f32::from_bits(x) as i32) as u32,
        IntUnOp::FloatToUint => f32::from_bits(x) as u32,
        IntUnOp::IntToBool => u32::from(x != 0).wrapping_neg(),
        IntUnOp::BoolToInt => u32::from(x != 0),
    }
}

/// Evaluates one raw 32-bit `BitOp` exactly as the VM lanes do.
pub(crate) fn bit_bin_bits(op: BitOp, x: u32, y: u32) -> u32 {
    match op {
        BitOp::And => x & y,
        BitOp::Or => x | y,
        BitOp::Xor => x ^ y,
        BitOp::Shl => x.wrapping_shl(y),
        BitOp::Shr => (x as i32).wrapping_shr(y) as u32,
        BitOp::UShr => x.wrapping_shr(y),
    }
}

/// Evaluates one raw 32-bit `BitUnOp` exactly as the VM lanes do.
pub(crate) fn bit_un_bits(op: BitUnOp, x: u32) -> u32 {
    let sx = x as i32;
    match op {
        BitUnOp::BitCount => x.count_ones(),
        BitUnOp::FindLsb => {
            if x == 0 {
                u32::MAX
            } else {
                x.trailing_zeros()
            }
        }
        BitUnOp::FindMsb => {
            if sx == 0 {
                u32::MAX
            } else if sx > 0 {
                (31 - sx.leading_zeros() as i32) as u32
            } else {
                (31 - (!sx as u32).leading_zeros() as i32) as u32
            }
        }
        BitUnOp::FindMsbU => {
            if x == 0 {
                u32::MAX
            } else {
                31 - x.leading_zeros()
            }
        }
        BitUnOp::BitfieldReverse => x.reverse_bits(),
    }
}

fn arith_op(op: Arith) -> fn(u16, u16, u16) -> Op {
    match op {
        Arith::Add => |dst, a, b| Op::Add { dst, a, b },
        Arith::Sub => |dst, a, b| Op::Sub { dst, a, b },
        Arith::Mul => |dst, a, b| Op::Mul { dst, a, b },
        Arith::Div => |dst, a, b| Op::Div { dst, a, b },
        Arith::Rem => |dst, a, b| Op::Mod { dst, a, b },
    }
}

/// Element count and element type when indexing: components of a vector, columns of a matrix,
/// elements of an array.
fn element_shape(ty: &Ty) -> Result<(usize, Ty), String> {
    match ty {
        Ty::Vec(kind, n) if *n > 1 => Ok((*n as usize, Ty::Vec(*kind, 1))),
        Ty::Mat { cols, rows } => Ok((*cols as usize, Ty::vec(*rows))),
        Ty::Array { elem, len } => Ok((*len as usize, elem.as_ref().clone())),
        _ => Err(err_cannot_index(ty)),
    }
}

/// Component indices of a swizzle over an `n`-component vector (`xyzw`, `rgba` or `stpq`).
pub fn swizzle_indices(selector: &str, n: u8) -> Result<Vec<usize>, String> {
    if selector.is_empty() || selector.len() > 4 {
        return Err(err_invalid_swizzle(selector));
    }
    selector
        .bytes()
        .map(|c| {
            let i = match c {
                b'x' | b'r' | b's' => 0,
                b'y' | b'g' | b't' => 1,
                b'z' | b'b' | b'p' => 2,
                b'w' | b'a' | b'q' => 3,
                _ => return Err(err_invalid_swizzle(selector)),
            };
            if i < n as usize {
                Ok(i)
            } else {
                Err(err_swizzle_range(selector, n))
            }
        })
        .collect()
}

#[cold]
#[inline(never)]
fn err_register_overflow(regs: usize) -> String {
    format!(
        "shader needs {regs} registers; the limit is {}",
        MAX_REGS - 1
    )
}

#[cold]
#[inline(never)]
fn err_register_limit() -> String {
    format!("shader needs more than {MAX_REGS} registers")
}

#[cold]
#[inline(never)]
fn err_too_many_ops() -> String {
    format!("shader emits more than {MAX_RAW_OPS} ops")
}

#[cold]
#[inline(never)]
fn err_too_many_inlines() -> String {
    format!("shader inlines more than {MAX_INLINED_CALLS} calls")
}

#[cold]
#[inline(never)]
fn err_lanes_too_large(what: &str, ty: &Ty) -> String {
    format!("{what} ({ty}) needs more than {MAX_REGS} scalar registers")
}

#[cold]
#[inline(never)]
fn err_ty_too_many_regs(ty: &Ty) -> String {
    format!("{ty} needs more than {MAX_REGS} scalar registers")
}

#[cold]
#[inline(never)]
fn err_not_enough_data(ty: &Ty) -> String {
    format!("not enough data for {ty}")
}

#[cold]
#[inline(never)]
fn err_not_a_struct(ty: &Ty) -> String {
    format!("{ty} is not a struct")
}

#[cold]
#[inline(never)]
fn err_no_field(name: &str, struct_name: &str) -> String {
    format!("no field '{name}' in struct {struct_name}")
}

#[cold]
#[inline(never)]
fn err_field_outside(name: &str, ty: &Ty) -> String {
    format!("field '{name}' is outside {ty}")
}

#[cold]
#[inline(never)]
fn err_mismatched_operands(a: &Ty, b: &Ty) -> String {
    format!("mismatched operand types {a} and {b}")
}

#[cold]
#[inline(never)]
fn err_cannot_convert(from: &Ty, to: &Ty) -> String {
    format!("cannot convert {from} to {to}")
}

#[cold]
#[inline(never)]
fn err_too_many_ctor_args(ty: &Ty) -> String {
    format!("too many arguments to {ty} constructor")
}

#[cold]
#[inline(never)]
fn err_not_enough_ctor_data(ty: &Ty) -> String {
    format!("not enough data for {ty} constructor")
}

#[cold]
#[inline(never)]
fn err_ctor_no_args(ty: &Ty) -> String {
    format!("{ty} constructor requires at least one argument")
}

#[cold]
#[inline(never)]
fn err_unknown_struct() -> String {
    "unknown struct".into()
}

#[cold]
#[inline(never)]
fn err_struct_field_count(name: &str, need: usize, found: usize) -> String {
    format!("struct {name} needs {need} field value(s), found {found}")
}

#[cold]
#[inline(never)]
fn err_array_ctor_count(ty: &Ty, len: u32, found: usize) -> String {
    format!("{ty} needs {len} element(s), found {found}")
}

#[cold]
#[inline(never)]
fn err_cannot_swizzle(ty: &Ty) -> String {
    format!("cannot swizzle {ty}")
}

#[cold]
#[inline(never)]
fn err_invalid_swizzle(selector: &str) -> String {
    format!("invalid swizzle .{selector}")
}

#[cold]
#[inline(never)]
fn err_swizzle_range(selector: &str, n: u8) -> String {
    format!("swizzle .{selector} out of range for a {n}-component vector")
}

#[cold]
#[inline(never)]
fn err_cannot_index(ty: &Ty) -> String {
    format!("cannot index {ty}")
}

#[cold]
#[inline(never)]
fn err_index_out_of_range(i: impl fmt::Display, ty: &Ty) -> String {
    format!("index {i} out of range for {ty}")
}

#[cold]
#[inline(never)]
fn err_read_only(name: &str) -> String {
    format!("cannot assign to '{name}': it is read-only")
}

#[cold]
#[inline(never)]
fn err_repeated_swizzle(selector: &str) -> String {
    format!("assignment target .{selector} repeats a component")
}

#[cold]
#[inline(never)]
fn err_negate_bool() -> String {
    "cannot negate a bool".into()
}

#[cold]
#[inline(never)]
fn err_negate_aggregate(ty: &Ty) -> String {
    format!("cannot negate {ty}")
}

#[cold]
#[inline(never)]
fn err_matrix_mul(a: &Ty, b: &Ty) -> String {
    format!("cannot multiply {a} by {b}")
}

#[cold]
#[inline(never)]
fn err_matrix_ctor_matrix_arg(ty: &Ty) -> String {
    format!("{ty} constructor can take a matrix only as its single argument")
}

#[cold]
#[inline(never)]
fn err_arith_numbers(a: &Ty, b: &Ty) -> String {
    format!("arithmetic needs numbers, found {a} and {b}")
}

#[cold]
#[inline(never)]
fn err_bools_unordered() -> String {
    "bools are not ordered".into()
}

#[cold]
#[inline(never)]
fn err_logic_bools(a: &Ty, b: &Ty) -> String {
    format!("logical operators need bools, found {a} and {b}")
}

#[cold]
#[inline(never)]
fn err_not_bool(ty: &Ty) -> String {
    format!("'!' needs a bool, found {ty}")
}

#[cold]
#[inline(never)]
fn err_condition_bool(ty: &Ty) -> String {
    format!("condition must be a bool, found {ty}")
}

#[cold]
#[inline(never)]
fn err_condition_match(cond: &Ty, ty: &Ty) -> String {
    format!("condition {cond} does not match {ty}")
}

#[cold]
#[inline(never)]
fn err_condition_scalar(ty: &Ty) -> String {
    format!("condition must be a scalar, found {ty}")
}

#[cold]
#[inline(never)]
fn err_bitwise_ints(a: &Ty, b: &Ty) -> String {
    format!("bitwise operators need integers, found {a} and {b}")
}

#[cold]
#[inline(never)]
fn err_transpose_matrix(ty: &Ty) -> String {
    format!("transpose needs a matrix, found {ty}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emit_stops_at_max_raw_ops_and_finish_reports_it() {
        let mut b = Builder::new();
        for _ in 0..MAX_RAW_OPS + 8 {
            b.emit(Op::Discard);
        }
        assert_eq!(
            b.ops().len(),
            MAX_RAW_OPS,
            "no op past the cap may be stored"
        );
        let err = b
            .finish(ShaderStage::Fragment, ShaderReflection::default())
            .expect_err("over the cap");
        assert!(err.contains("ops"), "{err}");
    }

    #[test]
    fn array_lanes_never_wrap_on_wasm32() {
        let big = Ty::array(Ty::array(Ty::FLOAT, 4096), 4096);
        assert_eq!(big.lanes(), MAX_ARRAY_LANES);
        assert!(big.lanes() <= u16::MAX as usize);
    }

    #[test]
    fn checked_lanes_reports_overflow_instead_of_clamping() {
        let big = Ty::array(Ty::array(Ty::FLOAT, 4096), 4096);
        assert_eq!(big.lanes(), MAX_ARRAY_LANES);
        assert_eq!(
            big.checked_lanes(),
            Some(16_777_216),
            "the exact product, not the clamp"
        );
        assert_eq!(Ty::array(Ty::vec(4), 16).checked_lanes(), Some(64));
        assert_eq!(Ty::array(Ty::vec(4), 1024).checked_lanes(), Some(4_096));
        // `float[2][2^32 - 1][2^32 - 1]` overflows the `usize` product: unknown, so rejected.
        let overflow = Ty::array(Ty::array(Ty::array(Ty::FLOAT, u32::MAX), u32::MAX), 2);
        assert_eq!(overflow.checked_lanes(), None);
    }

    #[test]
    fn part_past_the_registers_does_not_panic() {
        let mut b = Builder::new();
        let v = b.alloc(&Ty::array(Ty::vec(4), 4));
        assert_eq!(v.part(Ty::vec(4), 12).lanes().len(), 4);
        assert!(v.try_part(Ty::vec(4), 12).is_some());
        // 14..18 runs past the 16 registers: no panic, and the value keeps its width.
        assert!(v.try_part(Ty::vec(4), 14).is_none());
        let fallback = v.part(Ty::vec(4), 14);
        assert_eq!(fallback.lanes().len(), 4);
        assert_eq!(b.check(), Ok(()), "a read is not a compile failure");
    }

    #[test]
    fn alloc_past_the_register_file_aborts() {
        let mut b = Builder::new();
        let _ = b.alloc(&Ty::array(Ty::vec(4), 16_384));
        let err = b.check().expect_err("65536 lanes exceed the register file");
        assert!(err.contains("scalar registers"), "{err}");
        let err = b
            .finish(ShaderStage::Fragment, ShaderReflection::default())
            .expect_err("aborted");
        assert!(err.contains("scalar registers"), "{err}");
    }

    #[test]
    fn inlined_calls_are_capped_eagerly() {
        let mut b = Builder::new();
        for _ in 0..MAX_INLINED_CALLS {
            b.begin_inline().expect("under the cap");
        }
        let err = b.begin_inline().expect_err("over the cap");
        assert!(err.contains("inlines more than"), "{err}");
        assert_eq!(b.check(), Err(err));
    }
}
