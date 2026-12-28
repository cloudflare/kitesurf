// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Backend-agnostic Typed SSA Intermediate Representation (`ts-aot-ir`). Shared by Backend A
//! (Gale-Wind AOT `ks-abi-v1`) and future Backend B (WasmGC + JS String Builtins).

use std::fmt::Write as _;

use rustc_hash::FxHashMap;

use crate::typed_hir::TypedBody;
use crate::types::{AotReport, IrType, ShapeDef, ShapeId, Span, Tier, TypedArrayKind};

/// SSA value identifier local to one `FnIr`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ValueId(pub u32);

/// Basic block identifier local to one `FnIr`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct BlockId(pub u32);

/// Function identifier within a `ModuleIr`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct FnId(pub u32);

/// Binary arithmetic, bitwise, and comparison operations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
}

/// Unary operations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
}

/// Runtime boundary guard inserted for Tier 2 values (eliminable when dominated or Tier 1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum GuardKind {
    Type(IrType),
    Shape(ShapeId),
    ArrayKind(IrType),
    Bounds,
    NoHole,
    NoOverflow,
}

/// Typed SSA instruction payload.
#[derive(Clone, PartialEq, Debug)]
pub enum InstKind {
    ConstI32(i32),
    ConstF64(f64),
    ConstBool(bool),
    ConstStr(String),
    ConstNull,
    ConstUndef,
    Param(u32),
    Phi(Vec<(BlockId, ValueId)>),
    Bin {
        op: BinOp,
        lhs: ValueId,
        rhs: ValueId,
        no_overflow: bool,
    },
    Un {
        op: UnOp,
        val: ValueId,
    },
    Guard {
        kind: GuardKind,
        val: ValueId,
        index: Option<ValueId>,
        eliminated: bool,
    },
    StructNew {
        shape: ShapeId,
        fields: Vec<ValueId>,
    },
    StructGet {
        obj: ValueId,
        shape: ShapeId,
        field_idx: u32,
    },
    StructSet {
        obj: ValueId,
        shape: ShapeId,
        field_idx: u32,
        val: ValueId,
    },
    ArrayNew {
        elem_ty: IrType,
        len: Option<ValueId>,
    },
    ArrayGet {
        arr: ValueId,
        idx: ValueId,
        in_bounds: bool,
        no_hole: bool,
    },
    ArraySet {
        arr: ValueId,
        idx: ValueId,
        val: ValueId,
        in_bounds: bool,
    },
    ArrayLen {
        arr: ValueId,
    },
    TypedArrayNew {
        kind: TypedArrayKind,
        len: ValueId,
    },
    TypedArrayGet {
        arr: ValueId,
        idx: ValueId,
        in_bounds: bool,
    },
    TypedArraySet {
        arr: ValueId,
        idx: ValueId,
        val: ValueId,
        in_bounds: bool,
    },
    TypedArrayLen {
        arr: ValueId,
    },
    StrLen {
        s: ValueId,
    },
    StrCharCodeAt {
        s: ValueId,
        idx: ValueId,
    },
    CallDirect {
        callee: FnId,
        args: Vec<ValueId>,
    },
    CallIntrinsic {
        path: String,
        args: Vec<ValueId>,
    },
    CallDynamic {
        callee: ValueId,
        args: Vec<ValueId>,
    },
    JsonParse {
        raw: ValueId,
    },
    UnsafeCast {
        val: ValueId,
        target: IrType,
    },
}

/// One SSA instruction carrying its static type, soundness tier, and optional source span.
#[derive(Clone, Debug)]
pub struct Inst {
    pub id: ValueId,
    pub kind: InstKind,
    pub ty: IrType,
    pub tier: Tier,
    pub span: Option<Span>,
    pub in_loop: bool,
}

/// Control-flow terminator of a basic block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Terminator {
    Jump(BlockId),
    Branch {
        cond: ValueId,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    Return(Option<ValueId>),
    Deopt {
        reason: String,
    },
}

/// Basic block in `FnIr`.
#[derive(Clone, Debug)]
pub struct BlockIr {
    pub id: BlockId,
    pub insts: Vec<Inst>,
    pub term: Terminator,
}

/// Single function lowered to Typed SSA IR.
#[derive(Clone, Debug)]
pub struct FnIr {
    pub id: FnId,
    pub name: String,
    pub exported: bool,
    pub params: Vec<(String, IrType, Tier)>,
    pub ret: IrType,
    pub blocks: Vec<BlockIr>,
    /// Optional structured typed HIR for Tier 1 functions lowered to WasmGC.
    pub typed_body: Option<TypedBody>,
    pub locals: FxHashMap<String, (IrType, Tier)>,
    pub has_unsafe_boundary: bool,
    pub calls_to: Vec<String>,
}

/// Whole-bundle backend-agnostic Typed SSA IR module.
#[derive(Clone, Debug, Default)]
pub struct ModuleIr {
    pub file: String,
    pub js_source: String,
    pub shapes: Vec<ShapeDef>,
    pub shape_by_name: FxHashMap<String, ShapeId>,
    pub functions: Vec<FnIr>,
    pub fn_by_name: FxHashMap<String, FnId>,
    pub report: AotReport,
}

impl ModuleIr {
    /// Looks up a closed/open shape definition by name.
    pub fn shape(&self, name: &str) -> Option<&ShapeDef> {
        let id = self.shape_by_name.get(name)?;
        self.shapes.get(id.0 as usize)
    }

    /// Looks up a function IR by name.
    pub fn function(&self, name: &str) -> Option<&FnIr> {
        let id = self.fn_by_name.get(name)?;
        self.functions.get(id.0 as usize)
    }

    /// Formats a human-readable dump of the Typed SSA IR for diagnostics and tests.
    pub fn dump_ir(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "; module {}", self.file);
        for s in &self.shapes {
            let tag = if s.closed { "closed" } else { "open" };
            let _ = write!(out, "shape #{} {} ({tag}) {{", s.id.0, s.name);
            for (i, (k, ty)) in s.fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{k}: {ty:?}");
            }
            out.push_str("}\n");
        }
        for f in &self.functions {
            let vis = if f.exported { "export " } else { "" };
            let _ = write!(out, "{vis}fn @{} (", f.name);
            for (i, (p, ty, tier)) in f.params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{p}: {ty:?} [{}]", tier.as_str());
            }
            let _ = writeln!(out, ") -> {:?} {{", f.ret);
            for b in &f.blocks {
                let _ = writeln!(out, "  bb{}:", b.id.0);
                for inst in &b.insts {
                    let _ = writeln!(
                        out,
                        "    v{} = {:?} : {:?} [{}]",
                        inst.id.0,
                        inst.kind,
                        inst.ty,
                        inst.tier.as_str()
                    );
                }
                let _ = writeln!(out, "    term {:?}", b.term);
            }
            out.push_str("}\n");
        }
        out
    }
}
