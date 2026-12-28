// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Typed structured HIR lowered from Tier 1 TypeScript bodies. Every expression carries its
//! resolved `IrType` and `ShapeId`/`FnId` so structured Wasm backends (such as `ts-aot-wasmgc`)
//! emit valid structured WasmGC control flow directly without a relooper.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::ir::{BinOp, FnId, UnOp};
use crate::types::{IrType, ShapeDef, ShapeId, TypedArrayKind};

/// One typed statement in a structured Tier 1 function body.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedStmt {
    Let {
        slot: u32,
        ty: IrType,
        init: TypedExpr,
    },
    Assign {
        slot: u32,
        val: TypedExpr,
    },
    ArraySet {
        arr_slot: u32,
        kind: TypedArrayKind,
        idx: TypedExpr,
        val: TypedExpr,
    },
    If {
        cond: TypedExpr,
        then_body: Vec<TypedStmt>,
        else_body: Vec<TypedStmt>,
    },
    While {
        cond: TypedExpr,
        body: Vec<TypedStmt>,
    },
    Return(Option<TypedExpr>),
    Expr(TypedExpr),
}

/// One typed expression carrying its resolved `IrType`.
#[derive(Clone, Debug, PartialEq)]
pub struct TypedExpr {
    pub ty: IrType,
    pub kind: ExprKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Int(i32),
    Float(f64),
    Bool(bool),
    Local(u32),
    Bin {
        op: BinOp,
        lhs: Box<TypedExpr>,
        rhs: Box<TypedExpr>,
    },
    Un {
        op: UnOp,
        val: Box<TypedExpr>,
    },
    StructNew {
        shape: ShapeId,
        fields: Vec<TypedExpr>,
    },
    StructGet {
        obj: Box<TypedExpr>,
        shape: ShapeId,
        field_idx: u32,
    },
    TypedArrayNew {
        kind: TypedArrayKind,
        len: Box<TypedExpr>,
    },
    TypedArrayGet {
        arr: Box<TypedExpr>,
        kind: TypedArrayKind,
        idx: Box<TypedExpr>,
    },
    TypedArrayLen {
        arr: Box<TypedExpr>,
        kind: TypedArrayKind,
    },
    StrLen(Box<TypedExpr>),
    StrCharCodeAt {
        s: Box<TypedExpr>,
        idx: Box<TypedExpr>,
    },
    CallDirect {
        callee: FnId,
        args: Vec<TypedExpr>,
    },
    CallIntrinsic {
        name: String,
        args: Vec<TypedExpr>,
    },
}

/// Structured Tier 1 body attached to `FnIr` when every construct lowers cleanly to typed WasmGC.
#[derive(Clone, Debug)]
pub struct TypedBody {
    pub locals: Vec<IrType>,
    pub stmts: Vec<TypedStmt>,
}

/// Context needed to parse a function body into `TypedBody`.
pub struct HirContext<'a> {
    pub shapes: &'a [ShapeDef],
    pub shape_by_name: &'a FxHashMap<String, ShapeId>,
    pub fn_sigs: &'a FxHashMap<String, (FnId, IrType)>,
}

/// Attempts to parse a function's stripped JS body (between `{` and `}`) into a `TypedBody`.
/// Returns `None` if the function uses dynamic constructs outside the Tier 1 WasmGC subset.
pub fn lower_body(
    body_src: &str,
    params: &[(String, IrType)],
    ctx: &HirContext<'_>,
) -> Option<TypedBody> {
    let toks = lex_body(body_src);
    let mut p = Parser {
        toks,
        pos: 0,
        slots: FxHashMap::default(),
        locals: Vec::new(),
        ctx,
    };
    for (name, ty) in params {
        let slot = p.locals.len() as u32;
        p.locals.push(ty.clone());
        p.slots.insert(name.clone(), slot);
    }
    let stmts = p.parse_stmt_list(None)?;
    let mut body = TypedBody {
        locals: p.locals,
        stmts,
    };
    scalar_replace_structs(&mut body, ctx.shapes);
    optimize_body(&mut body);
    Some(body)
}

/// Runs semantics-preserving AST folds and control-flow cleanup on a typed body.
fn optimize_body(body: &mut TypedBody) {
    body.stmts = optimize_stmts(std::mem::take(&mut body.stmts));
    loop {
        let mut changed = false;
        let consts = collect_immutable_consts(&body.stmts);
        if !consts.is_empty() {
            let stmts = std::mem::take(&mut body.stmts);
            let (next, substituted) = substitute_consts(stmts, &consts);
            body.stmts = optimize_stmts(next);
            changed |= substituted;
        }
        if let Some(next) = propagate_local_copies(&body.stmts) {
            body.stmts = optimize_stmts(next);
            changed = true;
        }
        let stmts = std::mem::take(&mut body.stmts);
        let (next, removed) = eliminate_dead_lets(stmts);
        body.stmts = if removed { optimize_stmts(next) } else { next };
        changed |= removed;
        if !changed {
            break;
        }
    }
}

/// Drops dead pure `Let`s whose slot is never read or assigned elsewhere in the body.
fn eliminate_dead_lets(stmts: Vec<TypedStmt>) -> (Vec<TypedStmt>, bool) {
    let mut reads = FxHashSet::default();
    collect_local_reads(&stmts, &mut reads);
    let mut assigns = FxHashSet::default();
    collect_assign_slots(&stmts, &mut assigns);
    let mut changed = false;
    let out = prune_dead_lets(stmts, &reads, &assigns, &mut changed);
    (out, changed)
}

fn prune_dead_lets(
    stmts: Vec<TypedStmt>,
    reads: &FxHashSet<u32>,
    assigns: &FxHashSet<u32>,
    changed: &mut bool,
) -> Vec<TypedStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            TypedStmt::Let { slot, init, .. }
                if !reads.contains(&slot) && !assigns.contains(&slot) && is_pure_init(&init) =>
            {
                *changed = true;
            }
            TypedStmt::If {
                cond,
                then_body,
                else_body,
            } => out.push(TypedStmt::If {
                cond,
                then_body: prune_dead_lets(then_body, reads, assigns, changed),
                else_body: prune_dead_lets(else_body, reads, assigns, changed),
            }),
            TypedStmt::While { cond, body } => out.push(TypedStmt::While {
                cond,
                body: prune_dead_lets(body, reads, assigns, changed),
            }),
            other => out.push(other),
        }
    }
    out
}

fn collect_assign_slots(stmts: &[TypedStmt], slots: &mut FxHashSet<u32>) {
    for stmt in stmts {
        match stmt {
            TypedStmt::Assign { slot, .. } => {
                slots.insert(*slot);
            }
            TypedStmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_assign_slots(then_body, slots);
                collect_assign_slots(else_body, slots);
            }
            TypedStmt::While { body, .. } => collect_assign_slots(body, slots),
            _ => {}
        }
    }
}

/// A pure initializer neither calls, writes, nor can trap when evaluated and discarded.
fn is_pure_init(expr: &TypedExpr) -> bool {
    match &expr.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Local(_) => true,
        ExprKind::Un { val, .. } => is_pure_init(val),
        ExprKind::Bin { op, lhs, rhs } => {
            is_pure_init(lhs) && is_pure_init(rhs) && is_pure_divisor(*op, rhs)
        }
        _ => false,
    }
}

fn is_pure_divisor(op: BinOp, rhs: &TypedExpr) -> bool {
    if !matches!(op, BinOp::Div | BinOp::Mod) {
        return true;
    }
    match &rhs.kind {
        ExprKind::Int(k) => *k != 0 && *k != -1,
        ExprKind::Float(f) => *f != 0.0,
        _ => false,
    }
}

/// Propagates top-level `let y = x` copies when `y` has one write and `x` is immutable.
fn propagate_local_copies(stmts: &[TypedStmt]) -> Option<Vec<TypedStmt>> {
    let mut writes: FxHashMap<u32, usize> = FxHashMap::default();
    for stmt in stmts {
        count_writes_stmt(stmt, &mut writes);
    }
    let mut top_lets: FxHashMap<u32, usize> = FxHashMap::default();
    for (index, stmt) in stmts.iter().enumerate() {
        if let TypedStmt::Let { slot, .. } = stmt {
            top_lets.insert(*slot, index);
        }
    }
    let mut copies: FxHashMap<u32, (u32, IrType)> = FxHashMap::default();
    for (index, stmt) in stmts.iter().enumerate() {
        let TypedStmt::Let { slot: y, ty, init } = stmt else {
            continue;
        };
        let ExprKind::Local(x) = &init.kind else {
            continue;
        };
        if *y == *x || writes.get(y).copied() != Some(1) {
            continue;
        }
        let immutable = match writes.get(x).copied().unwrap_or(0) {
            0 => true,
            1 => top_lets.get(x).is_some_and(|&pos| pos < index),
            _ => false,
        };
        if immutable {
            let root = copies.get(x).map_or(*x, |(root, _)| *root);
            copies.insert(*y, (root, ty.clone()));
        }
    }
    if copies.is_empty() {
        return None;
    }
    let mut env: FxHashMap<u32, TypedExpr> = copies
        .iter()
        .map(|(&slot, (root, ty))| {
            let kind = ExprKind::Local(*root);
            (
                slot,
                TypedExpr {
                    ty: ty.clone(),
                    kind,
                },
            )
        })
        .collect();
    let kept: Vec<TypedStmt> = stmts
        .iter()
        .filter(|&stmt| !matches!(stmt, TypedStmt::Let { slot, .. } if copies.contains_key(slot)))
        .cloned()
        .collect();
    let empty = FxHashMap::default();
    let mut changed = false;
    Some(subst_stmts(kept, &empty, &mut env, &mut changed))
}

fn optimize_stmts(stmts: Vec<TypedStmt>) -> Vec<TypedStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            TypedStmt::Let { slot, ty, init } => out.push(TypedStmt::Let {
                slot,
                ty,
                init: fold_expr(init),
            }),
            TypedStmt::Assign { slot, val } => out.push(TypedStmt::Assign {
                slot,
                val: fold_expr(val),
            }),
            TypedStmt::ArraySet {
                arr_slot,
                kind,
                idx,
                val,
            } => out.push(TypedStmt::ArraySet {
                arr_slot,
                kind,
                idx: fold_expr(idx),
                val: fold_expr(val),
            }),
            TypedStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let cond = fold_expr(cond);
                let then_body = optimize_stmts(then_body);
                let else_body = optimize_stmts(else_body);
                if let Some(truthy) = const_truthiness(&cond) {
                    out.extend(if truthy { then_body } else { else_body });
                } else if then_body == else_body && is_pure_init(&cond) {
                    out.extend(then_body);
                } else if then_body.is_empty() && else_body.is_empty() && !is_pure_init(&cond) {
                    out.push(TypedStmt::Expr(cond));
                } else if !else_body.is_empty() && always_returns(&then_body) {
                    out.push(TypedStmt::If {
                        cond,
                        then_body,
                        else_body: Vec::new(),
                    });
                    out.extend(else_body);
                } else {
                    let (cond, then_body, else_body) =
                        swap_not_bool_branch(cond, then_body, else_body);
                    let (cond, then_body, else_body) =
                        invert_empty_then(cond, then_body, else_body);
                    out.push(TypedStmt::If {
                        cond,
                        then_body,
                        else_body,
                    });
                }
            }
            TypedStmt::While { cond, body } => {
                let cond = fold_expr(cond);
                let body = optimize_stmts(body);
                if !matches!(&cond.kind, ExprKind::Bool(false)) {
                    out.push(TypedStmt::While { cond, body });
                }
            }
            TypedStmt::Return(expr) => {
                out.push(TypedStmt::Return(expr.map(fold_expr)));
                break;
            }
            TypedStmt::Expr(expr) => out.push(TypedStmt::Expr(fold_expr(expr))),
        }
    }
    eliminate_dead_stores(out)
}

/// Drops pure stores immediately overwritten by a store to the same slot.
fn eliminate_dead_stores(stmts: Vec<TypedStmt>) -> Vec<TypedStmt> {
    let mut out: Vec<TypedStmt> = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        let TypedStmt::Assign { slot, val } = stmt else {
            out.push(stmt);
            continue;
        };
        let pending = match out.last_mut() {
            Some(prev) => merge_overwritten_store(prev, slot, val),
            None => Err(val),
        };
        if let Err(val) = pending {
            out.push(TypedStmt::Assign { slot, val });
        }
    }
    out
}

/// Merges a store into the preceding pure store to the same slot when sound.
fn merge_overwritten_store(
    prev: &mut TypedStmt,
    slot: u32,
    val: TypedExpr,
) -> Result<(), TypedExpr> {
    match prev {
        TypedStmt::Assign {
            slot: prev_slot,
            val: prev_val,
        } if *prev_slot == slot && is_pure_init(prev_val) && !expr_uses_local(&val, slot) => {
            *prev_val = val;
            return Ok(());
        }
        TypedStmt::Let {
            slot: prev_slot,
            init: prev_init,
            ..
        } if *prev_slot == slot && is_pure_init(prev_init) && !expr_uses_local(&val, slot) => {
            *prev_init = val;
            return Ok(());
        }
        _ => {}
    }
    Err(val)
}

/// True when every path through `stmts` ends in a `Return`.
fn always_returns(stmts: &[TypedStmt]) -> bool {
    match stmts.last() {
        Some(TypedStmt::Return(_)) => true,
        Some(TypedStmt::If {
            then_body,
            else_body,
            ..
        }) => always_returns(then_body) && always_returns(else_body),
        _ => false,
    }
}

fn const_truthiness(cond: &TypedExpr) -> Option<bool> {
    match (&cond.kind, &cond.ty) {
        (ExprKind::Bool(b), _) => Some(*b),
        (ExprKind::Int(n), IrType::I32) => Some(*n != 0),
        _ => None,
    }
}

/// Swaps `if (!b) { A } else { B }` into `if (b) { B } else { A }` for Bool-typed `b`.
fn swap_not_bool_branch(
    cond: TypedExpr,
    mut then_body: Vec<TypedStmt>,
    mut else_body: Vec<TypedStmt>,
) -> (TypedExpr, Vec<TypedStmt>, Vec<TypedStmt>) {
    if !else_body.is_empty()
        && let ExprKind::Un {
            op: UnOp::Not,
            val: inner,
        } = &cond.kind
        && inner.ty == IrType::Bool
    {
        std::mem::swap(&mut then_body, &mut else_body);
        return ((**inner).clone(), then_body, else_body);
    }
    (cond, then_body, else_body)
}

/// Inverts `if (cmp) {} else { body }` so the emitter omits the empty `else` byte.
fn invert_empty_then(
    cond: TypedExpr,
    mut then_body: Vec<TypedStmt>,
    mut else_body: Vec<TypedStmt>,
) -> (TypedExpr, Vec<TypedStmt>, Vec<TypedStmt>) {
    if then_body.is_empty()
        && !else_body.is_empty()
        && let Some(inverted) = invert_i32_cond(&cond)
    {
        std::mem::swap(&mut then_body, &mut else_body);
        return (inverted, then_body, else_body);
    }
    (cond, then_body, else_body)
}

/// Inverts a proven I32/Bool comparison condition; f64 stays out for NaN semantics.
fn invert_i32_cond(cond: &TypedExpr) -> Option<TypedExpr> {
    let ExprKind::Bin { op, lhs, rhs } = &cond.kind else {
        return None;
    };
    if cond.ty != IrType::Bool || !is_int_or_bool(&lhs.ty) || !is_int_or_bool(&rhs.ty) {
        return None;
    }
    let inverted = invert_i32_cmp(*op)?;
    Some(TypedExpr {
        ty: IrType::Bool,
        kind: ExprKind::Bin {
            op: inverted,
            lhs: lhs.clone(),
            rhs: rhs.clone(),
        },
    })
}

fn const_value(expr: &TypedExpr) -> Option<TypedExpr> {
    match &expr.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => Some(expr.clone()),
        _ => None,
    }
}

/// Returns top-level constant `Let` slots that have exactly one write in the whole body.
fn collect_immutable_consts(stmts: &[TypedStmt]) -> FxHashMap<u32, TypedExpr> {
    let mut writes: FxHashMap<u32, usize> = FxHashMap::default();
    let mut consts: FxHashMap<u32, TypedExpr> = FxHashMap::default();
    for stmt in stmts {
        if let TypedStmt::Let { slot, init, .. } = stmt
            && let Some(value) = const_value(init)
        {
            consts.insert(*slot, value);
        }
        count_writes_stmt(stmt, &mut writes);
    }
    consts.retain(|slot, _| writes.get(slot).copied() == Some(1));
    consts
}

fn count_writes_stmt(stmt: &TypedStmt, writes: &mut FxHashMap<u32, usize>) {
    match stmt {
        TypedStmt::Let { slot, .. } | TypedStmt::Assign { slot, .. } => {
            *writes.entry(*slot).or_insert(0) += 1;
        }
        TypedStmt::If {
            then_body,
            else_body,
            ..
        } => {
            count_writes_list(then_body, writes);
            count_writes_list(else_body, writes);
        }
        TypedStmt::While { body, .. } => count_writes_list(body, writes),
        TypedStmt::ArraySet { .. } | TypedStmt::Return(_) | TypedStmt::Expr(_) => {}
    }
}

fn count_writes_list(stmts: &[TypedStmt], writes: &mut FxHashMap<u32, usize>) {
    for stmt in stmts {
        count_writes_stmt(stmt, writes);
    }
}

fn substitute_consts(
    stmts: Vec<TypedStmt>,
    consts: &FxHashMap<u32, TypedExpr>,
) -> (Vec<TypedStmt>, bool) {
    let mut env: FxHashMap<u32, TypedExpr> = FxHashMap::default();
    let mut changed = false;
    let mut out = subst_stmts(stmts, consts, &mut env, &mut changed);
    let mut used = FxHashSet::default();
    collect_local_reads(&out, &mut used);
    let before = out.len();
    out.retain(|stmt| match stmt {
        TypedStmt::Let { slot, .. } if consts.contains_key(slot) => used.contains(slot),
        _ => true,
    });
    if out.len() != before {
        changed = true;
    }
    (out, changed)
}

fn subst_stmts(
    stmts: Vec<TypedStmt>,
    consts: &FxHashMap<u32, TypedExpr>,
    env: &mut FxHashMap<u32, TypedExpr>,
    changed: &mut bool,
) -> Vec<TypedStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        match stmt {
            TypedStmt::Let { slot, ty, init } => {
                let init = subst_expr(init, env, changed);
                if let Some(k) = consts.get(&slot) {
                    env.insert(slot, k.clone());
                }
                out.push(TypedStmt::Let { slot, ty, init });
            }
            TypedStmt::Assign { slot, val } => out.push(TypedStmt::Assign {
                slot,
                val: subst_expr(val, env, changed),
            }),
            TypedStmt::ArraySet {
                arr_slot,
                kind,
                idx,
                val,
            } => out.push(TypedStmt::ArraySet {
                arr_slot,
                kind,
                idx: subst_expr(idx, env, changed),
                val: subst_expr(val, env, changed),
            }),
            TypedStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let cond = subst_expr(cond, env, changed);
                let then_body = subst_stmts(then_body, consts, env, changed);
                let else_body = subst_stmts(else_body, consts, env, changed);
                out.push(TypedStmt::If {
                    cond,
                    then_body,
                    else_body,
                });
            }
            TypedStmt::While { cond, body } => {
                let cond = subst_expr(cond, env, changed);
                let body = subst_stmts(body, consts, env, changed);
                out.push(TypedStmt::While { cond, body });
            }
            TypedStmt::Return(expr) => {
                out.push(TypedStmt::Return(expr.map(|e| subst_expr(e, env, changed))));
            }
            TypedStmt::Expr(expr) => out.push(TypedStmt::Expr(subst_expr(expr, env, changed))),
        }
    }
    out
}

fn subst_expr(expr: TypedExpr, env: &FxHashMap<u32, TypedExpr>, changed: &mut bool) -> TypedExpr {
    let ty = expr.ty;
    let kind = match expr.kind {
        ExprKind::Local(slot) => {
            if let Some(k) = env.get(&slot) {
                *changed = true;
                return k.clone();
            }
            ExprKind::Local(slot)
        }
        ExprKind::Bin { op, lhs, rhs } => ExprKind::Bin {
            op,
            lhs: Box::new(subst_expr(*lhs, env, changed)),
            rhs: Box::new(subst_expr(*rhs, env, changed)),
        },
        ExprKind::Un { op, val } => ExprKind::Un {
            op,
            val: Box::new(subst_expr(*val, env, changed)),
        },
        ExprKind::StructNew { shape, fields } => ExprKind::StructNew {
            shape,
            fields: fields
                .into_iter()
                .map(|f| subst_expr(f, env, changed))
                .collect(),
        },
        ExprKind::StructGet {
            obj,
            shape,
            field_idx,
        } => ExprKind::StructGet {
            obj: Box::new(subst_expr(*obj, env, changed)),
            shape,
            field_idx,
        },
        ExprKind::TypedArrayNew { kind, len } => ExprKind::TypedArrayNew {
            kind,
            len: Box::new(subst_expr(*len, env, changed)),
        },
        ExprKind::TypedArrayGet { arr, kind, idx } => ExprKind::TypedArrayGet {
            arr: Box::new(subst_expr(*arr, env, changed)),
            kind,
            idx: Box::new(subst_expr(*idx, env, changed)),
        },
        ExprKind::TypedArrayLen { arr, kind } => ExprKind::TypedArrayLen {
            arr: Box::new(subst_expr(*arr, env, changed)),
            kind,
        },
        ExprKind::StrLen(s) => ExprKind::StrLen(Box::new(subst_expr(*s, env, changed))),
        ExprKind::StrCharCodeAt { s, idx } => ExprKind::StrCharCodeAt {
            s: Box::new(subst_expr(*s, env, changed)),
            idx: Box::new(subst_expr(*idx, env, changed)),
        },
        ExprKind::CallDirect { callee, args } => ExprKind::CallDirect {
            callee,
            args: args
                .into_iter()
                .map(|a| subst_expr(a, env, changed))
                .collect(),
        },
        ExprKind::CallIntrinsic { name, args } => ExprKind::CallIntrinsic {
            name,
            args: args
                .into_iter()
                .map(|a| subst_expr(a, env, changed))
                .collect(),
        },
        other => other,
    };
    TypedExpr { ty, kind }
}

fn collect_local_reads(stmts: &[TypedStmt], used: &mut FxHashSet<u32>) {
    for stmt in stmts {
        match stmt {
            TypedStmt::Let { init, .. } => collect_expr_reads(init, used),
            TypedStmt::Assign { val, .. } => collect_expr_reads(val, used),
            TypedStmt::ArraySet {
                arr_slot, idx, val, ..
            } => {
                used.insert(*arr_slot);
                collect_expr_reads(idx, used);
                collect_expr_reads(val, used);
            }
            TypedStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                collect_expr_reads(cond, used);
                collect_local_reads(then_body, used);
                collect_local_reads(else_body, used);
            }
            TypedStmt::While { cond, body } => {
                collect_expr_reads(cond, used);
                collect_local_reads(body, used);
            }
            TypedStmt::Return(Some(e)) | TypedStmt::Expr(e) => collect_expr_reads(e, used),
            TypedStmt::Return(None) => {}
        }
    }
}

/// True when `expr` reads `slot` anywhere in its expression tree.
fn expr_uses_local(expr: &TypedExpr, slot: u32) -> bool {
    match &expr.kind {
        ExprKind::Local(found) => *found == slot,
        ExprKind::Bin { lhs, rhs, .. } => expr_uses_local(lhs, slot) || expr_uses_local(rhs, slot),
        ExprKind::Un { val, .. } => expr_uses_local(val, slot),
        ExprKind::StructNew { fields, .. }
        | ExprKind::CallDirect { args: fields, .. }
        | ExprKind::CallIntrinsic { args: fields, .. } => {
            fields.iter().any(|f| expr_uses_local(f, slot))
        }
        ExprKind::StructGet { obj, .. } => expr_uses_local(obj, slot),
        ExprKind::TypedArrayNew { len, .. } => expr_uses_local(len, slot),
        ExprKind::TypedArrayGet { arr, idx, .. } | ExprKind::StrCharCodeAt { s: arr, idx } => {
            expr_uses_local(arr, slot) || expr_uses_local(idx, slot)
        }
        ExprKind::TypedArrayLen { arr, .. } => expr_uses_local(arr, slot),
        ExprKind::StrLen(s) => expr_uses_local(s, slot),
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => false,
    }
}

fn collect_expr_reads(expr: &TypedExpr, used: &mut FxHashSet<u32>) {
    match &expr.kind {
        ExprKind::Local(slot) => {
            used.insert(*slot);
        }
        ExprKind::Bin { lhs, rhs, .. } => {
            collect_expr_reads(lhs, used);
            collect_expr_reads(rhs, used);
        }
        ExprKind::Un { val, .. } => collect_expr_reads(val, used),
        ExprKind::StructNew { fields, .. }
        | ExprKind::CallDirect { args: fields, .. }
        | ExprKind::CallIntrinsic { args: fields, .. } => {
            for f in fields {
                collect_expr_reads(f, used);
            }
        }
        ExprKind::StructGet { obj, .. } => collect_expr_reads(obj, used),
        ExprKind::TypedArrayNew { len, .. } => collect_expr_reads(len, used),
        ExprKind::TypedArrayGet { arr, idx, .. } | ExprKind::StrCharCodeAt { s: arr, idx } => {
            collect_expr_reads(arr, used);
            collect_expr_reads(idx, used);
        }
        ExprKind::TypedArrayLen { arr, .. } => collect_expr_reads(arr, used),
        ExprKind::StrLen(s) => collect_expr_reads(s, used),
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => {}
    }
}

/// Scalar Replacement of Aggregates (SRA): replaces any non-escaping local initialized by
/// `StructNew` whose only uses are `StructGet` with flat scalar locals, eliminating GC struct
/// allocations completely.
fn scalar_replace_structs(body: &mut TypedBody, shapes: &[ShapeDef]) {
    let mut candidates: FxHashMap<u32, ShapeId> = FxHashMap::default();
    collect_struct_lets(&body.stmts, &mut candidates);
    if candidates.is_empty() {
        return;
    }
    let mut escaped: FxHashMap<u32, bool> = FxHashMap::default();
    scan_struct_escapes(&body.stmts, &candidates, &mut escaped);
    let mut replacements: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
    let mut slots: Vec<u32> = candidates.keys().copied().collect();
    slots.sort_unstable();
    for slot in slots {
        if escaped.get(&slot).copied().unwrap_or(false) {
            continue;
        }
        let sid = candidates[&slot];
        let Some(shape) = shapes.get(sid.0 as usize) else {
            continue;
        };
        let mut field_slots = Vec::with_capacity(shape.fields.len());
        for (_, fty) in &shape.fields {
            let new_slot = body.locals.len() as u32;
            body.locals.push(fty.clone());
            field_slots.push(new_slot);
        }
        replacements.insert(slot, field_slots);
    }
    if !replacements.is_empty() {
        body.stmts = rewrite_stmts(std::mem::take(&mut body.stmts), &replacements);
    }
}

fn fold_expr(expr: TypedExpr) -> TypedExpr {
    let ty = expr.ty;
    let kind = match expr.kind {
        ExprKind::Bin { op, lhs, rhs } => {
            return fold_bin(op, fold_expr(*lhs), fold_expr(*rhs), ty);
        }
        ExprKind::Un { op, val } => return fold_un(op, fold_expr(*val), ty),
        ExprKind::StructNew { shape, fields } => ExprKind::StructNew {
            shape,
            fields: fields.into_iter().map(fold_expr).collect(),
        },
        ExprKind::StructGet {
            obj,
            shape,
            field_idx,
        } => ExprKind::StructGet {
            obj: Box::new(fold_expr(*obj)),
            shape,
            field_idx,
        },
        ExprKind::TypedArrayNew { kind, len } => ExprKind::TypedArrayNew {
            kind,
            len: Box::new(fold_expr(*len)),
        },
        ExprKind::TypedArrayGet { arr, kind, idx } => ExprKind::TypedArrayGet {
            arr: Box::new(fold_expr(*arr)),
            kind,
            idx: Box::new(fold_expr(*idx)),
        },
        ExprKind::TypedArrayLen { arr, kind } => ExprKind::TypedArrayLen {
            arr: Box::new(fold_expr(*arr)),
            kind,
        },
        ExprKind::StrLen(s) => ExprKind::StrLen(Box::new(fold_expr(*s))),
        ExprKind::StrCharCodeAt { s, idx } => ExprKind::StrCharCodeAt {
            s: Box::new(fold_expr(*s)),
            idx: Box::new(fold_expr(*idx)),
        },
        ExprKind::CallDirect { callee, args } => ExprKind::CallDirect {
            callee,
            args: args.into_iter().map(fold_expr).collect(),
        },
        ExprKind::CallIntrinsic { name, args } => ExprKind::CallIntrinsic {
            name,
            args: args.into_iter().map(fold_expr).collect(),
        },
        other => other,
    };
    TypedExpr { ty, kind }
}

fn fold_bin(op: BinOp, lhs: TypedExpr, rhs: TypedExpr, ty: IrType) -> TypedExpr {
    if let (ExprKind::Int(a), ExprKind::Int(b)) = (&lhs.kind, &rhs.kind) {
        let (a, b) = (*a, *b);
        match op {
            BinOp::Add => return int_expr(a.wrapping_add(b)),
            BinOp::Sub => return int_expr(a.wrapping_sub(b)),
            BinOp::Mul => return int_expr(a.wrapping_mul(b)),
            BinOp::Mod if b != 0 && !(a == i32::MIN && b == -1) => return int_expr(a % b),
            BinOp::BitAnd => return int_expr(a & b),
            BinOp::BitOr => return int_expr(a | b),
            BinOp::BitXor => return int_expr(a ^ b),
            BinOp::Shl => return int_expr(a.wrapping_shl((b & 31) as u32)),
            BinOp::Shr => return int_expr(a.wrapping_shr((b & 31) as u32)),
            BinOp::Ushr => return int_expr(((a as u32) >> ((b & 31) as u32)) as i32),
            BinOp::Lt => return bool_expr(a < b),
            BinOp::Le => return bool_expr(a <= b),
            BinOp::Gt => return bool_expr(a > b),
            BinOp::Ge => return bool_expr(a >= b),
            BinOp::Eq | BinOp::StrictEq => return bool_expr(a == b),
            BinOp::NotEq | BinOp::StrictNotEq => return bool_expr(a != b),
            _ => {}
        }
    }
    if let (ExprKind::Bool(a), ExprKind::Bool(b)) = (&lhs.kind, &rhs.kind) {
        match op {
            BinOp::BitAnd => return bool_expr(*a && *b),
            BinOp::BitOr => return bool_expr(*a || *b),
            BinOp::Eq | BinOp::StrictEq => return bool_expr(*a == *b),
            BinOp::NotEq | BinOp::StrictNotEq => return bool_expr(*a != *b),
            _ => {}
        }
    }
    if let Some(folded) = fold_bool_logic(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if let Some(folded) = fold_bool_eq(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if let Some(folded) = fold_i32_extrema_cmp(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if let Some(folded) = fold_i32_cmp_normalize(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if let Some(folded) = fold_neg_i32_eq(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if matches!(op, BinOp::Shl | BinOp::Shr | BinOp::Ushr)
        && lhs.ty == IrType::I32
        && rhs.ty == IrType::I32
        && let ExprKind::Int(k) = &rhs.kind
        && !(0..32).contains(k)
    {
        return fold_bin(op, lhs, int_expr(*k & 31), ty);
    }
    if let Some(folded) = fold_i32_div_mod(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if let Some(folded) = fold_same_operand(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if let Some(folded) = fold_identity(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if let Some(folded) = fold_neg_i32_arith(op, &lhs, &rhs, &ty) {
        return folded;
    }
    if op == BinOp::Mul && ty == IrType::F64 {
        let two = |e: &TypedExpr| matches!(&e.kind, ExprKind::Float(v) if *v == 2.0);
        let local = |e: &TypedExpr| matches!(&e.kind, ExprKind::Local(_));
        if two(&lhs) && local(&rhs) {
            let doubled = rhs.clone();
            return f64_add(rhs, doubled);
        }
        if two(&rhs) && local(&lhs) {
            let doubled = lhs.clone();
            return f64_add(lhs, doubled);
        }
    }
    TypedExpr {
        ty,
        kind: ExprKind::Bin {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
    }
}

/// True when a proven I32 expression cannot have bit 31 set (value >= 0).
fn is_nonneg_i32(e: &TypedExpr) -> bool {
    if e.ty != IrType::I32 {
        return false;
    }
    match &e.kind {
        ExprKind::Int(n) => *n >= 0,
        ExprKind::Bin {
            op: BinOp::BitAnd,
            lhs,
            rhs,
        } => is_nonneg_i32(lhs) || is_nonneg_i32(rhs),
        ExprKind::Bin {
            op: BinOp::Ushr,
            rhs,
            ..
        } => int_const_i32(rhs).is_some_and(|k| (1..32).contains(&k)),
        _ => false,
    }
}

/// Folds I32 div/mod by constants; masks and shifts need non-negative operands.
/// F64-typed `/` keeps float division because fractions and negatives differ.
fn fold_i32_div_mod(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr, ty: &IrType) -> Option<TypedExpr> {
    if lhs.ty != IrType::I32 || !matches!(op, BinOp::Div | BinOp::Mod) {
        return None;
    }
    let c = int_const_i32(rhs)?;
    if c == 1 {
        return match op {
            BinOp::Div => Some(lhs.clone()),
            BinOp::Mod if is_pure_init(lhs) => Some(int_expr(0)),
            _ => None,
        };
    }
    if *ty != IrType::I32 || !is_nonneg_i32(lhs) {
        return None;
    }
    let shift = pow2_shift(c)?;
    match op {
        BinOp::Div => Some(TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Bin {
                op: BinOp::Ushr,
                lhs: Box::new(lhs.clone()),
                rhs: Box::new(int_expr(shift as i32)),
            },
        }),
        BinOp::Mod => Some(TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Bin {
                op: BinOp::BitAnd,
                lhs: Box::new(lhs.clone()),
                rhs: Box::new(int_expr(c - 1)),
            },
        }),
        _ => None,
    }
}

fn bool_const(expr: &TypedExpr) -> Option<bool> {
    match &expr.kind {
        ExprKind::Bool(b) => Some(*b),
        _ => None,
    }
}

/// Folds boolean `&&`/`||` identities while preserving JS short-circuit side effects.
fn fold_bool_logic(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr, ty: &IrType) -> Option<TypedExpr> {
    if *ty != IrType::Bool {
        return None;
    }
    match (op, bool_const(lhs), bool_const(rhs)) {
        (BinOp::BitAnd, Some(true), _) | (BinOp::BitOr, Some(false), _) => Some(rhs.clone()),
        (BinOp::BitAnd, _, Some(true)) if lhs.ty == IrType::Bool => Some(lhs.clone()),
        (BinOp::BitOr, _, Some(false)) if lhs.ty == IrType::Bool => Some(lhs.clone()),
        (BinOp::BitAnd, Some(false), _) => Some(bool_expr(false)),
        (BinOp::BitOr, Some(true), _) => Some(bool_expr(true)),
        (BinOp::BitAnd, _, Some(false)) if is_pure_init(lhs) => Some(bool_expr(false)),
        (BinOp::BitOr, _, Some(true)) if is_pure_init(lhs) => Some(bool_expr(true)),
        _ => None,
    }
}

/// Folds `x === true` to `x` and `x === false` to `!x` for proven `Bool` operands.
fn fold_bool_eq(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr, ty: &IrType) -> Option<TypedExpr> {
    if *ty != IrType::Bool || !matches!(op, BinOp::Eq | BinOp::StrictEq) {
        return None;
    }
    let (x, lit) = match (bool_const(lhs), bool_const(rhs)) {
        (_, Some(b)) if lhs.ty == IrType::Bool => (lhs, b),
        (Some(b), _) if rhs.ty == IrType::Bool => (rhs, b),
        _ => return None,
    };
    if lit {
        return Some(x.clone());
    }
    Some(fold_un(UnOp::Not, x.clone(), IrType::Bool))
}

/// Folds I32 comparisons against the i32 range bounds; f64 stays out for NaN semantics.
fn fold_i32_extrema_cmp(
    op: BinOp,
    lhs: &TypedExpr,
    rhs: &TypedExpr,
    ty: &IrType,
) -> Option<TypedExpr> {
    if *ty != IrType::Bool {
        return None;
    }
    if lhs.ty == IrType::I32
        && is_pure_init(lhs)
        && let ExprKind::Int(bound) = &rhs.kind
    {
        let folded = match (op, *bound) {
            (BinOp::Lt, i32::MIN) | (BinOp::Gt, i32::MAX) => Some(false),
            (BinOp::Ge, i32::MIN) | (BinOp::Le, i32::MAX) => Some(true),
            _ => None,
        };
        if let Some(value) = folded {
            return Some(bool_expr(value));
        }
    }
    if rhs.ty == IrType::I32
        && is_pure_init(rhs)
        && let ExprKind::Int(bound) = &lhs.kind
    {
        let folded = match (op, *bound) {
            (BinOp::Gt, i32::MIN) | (BinOp::Lt, i32::MAX) => Some(false),
            (BinOp::Le, i32::MIN) | (BinOp::Ge, i32::MAX) => Some(true),
            _ => None,
        };
        if let Some(value) = folded {
            return Some(bool_expr(value));
        }
    }
    None
}

/// Folds pure same-operand self-ops; never F64 (NaN) or impure calls.
fn fold_same_operand(
    op: BinOp,
    lhs: &TypedExpr,
    rhs: &TypedExpr,
    ty: &IrType,
) -> Option<TypedExpr> {
    if lhs != rhs || !is_pure_init(lhs) {
        return None;
    }
    match lhs.ty {
        IrType::I32 => fold_same_i32(op, lhs, ty),
        IrType::Bool => fold_same_bool(op, lhs, ty),
        _ => None,
    }
}

/// Folds pure I32 self-ops; requires matching result type and never folds F64.
fn fold_same_i32(op: BinOp, lhs: &TypedExpr, ty: &IrType) -> Option<TypedExpr> {
    match op {
        BinOp::Sub | BinOp::BitXor if *ty == IrType::I32 => Some(int_expr(0)),
        BinOp::BitAnd | BinOp::BitOr if *ty == IrType::I32 => Some(TypedExpr {
            ty: ty.clone(),
            kind: lhs.kind.clone(),
        }),
        BinOp::Eq | BinOp::StrictEq | BinOp::Le | BinOp::Ge if *ty == IrType::Bool => {
            Some(bool_expr(true))
        }
        BinOp::NotEq | BinOp::StrictNotEq | BinOp::Lt | BinOp::Gt if *ty == IrType::Bool => {
            Some(bool_expr(false))
        }
        _ => None,
    }
}

/// Folds pure Bool self-comparisons and bool-coerced bit ops; never F64.
fn fold_same_bool(op: BinOp, lhs: &TypedExpr, ty: &IrType) -> Option<TypedExpr> {
    match op {
        BinOp::Eq | BinOp::StrictEq if *ty == IrType::Bool => Some(bool_expr(true)),
        BinOp::NotEq | BinOp::StrictNotEq if *ty == IrType::Bool => Some(bool_expr(false)),
        BinOp::Le | BinOp::Ge if *ty == IrType::Bool => Some(bool_expr(true)),
        BinOp::Lt | BinOp::Gt if *ty == IrType::Bool => Some(bool_expr(false)),
        BinOp::BitAnd | BinOp::BitOr if *ty == IrType::I32 => Some(TypedExpr {
            ty: ty.clone(),
            kind: lhs.kind.clone(),
        }),
        BinOp::BitXor if *ty == IrType::I32 => Some(int_expr(0)),
        _ => None,
    }
}

/// Folds algebraic identities over proven I32/Bool values; never F64.
fn fold_identity(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr, ty: &IrType) -> Option<TypedExpr> {
    if lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
        return None;
    }
    if matches!(&rhs.kind, ExprKind::Int(0)) {
        match op {
            BinOp::Add
            | BinOp::Sub
            | BinOp::BitOr
            | BinOp::BitXor
            | BinOp::Shl
            | BinOp::Shr
            | BinOp::Ushr => return Some(lhs.clone()),
            BinOp::Mul | BinOp::BitAnd if is_pure_init(lhs) => return Some(int_expr(0)),
            _ => {}
        }
    }
    if matches!(&lhs.kind, ExprKind::Int(0)) {
        match op {
            BinOp::Add | BinOp::BitOr | BinOp::BitXor => return Some(rhs.clone()),
            BinOp::Mul | BinOp::BitAnd if is_pure_init(rhs) => return Some(int_expr(0)),
            BinOp::Shl | BinOp::Shr | BinOp::Ushr if is_pure_init(rhs) => {
                return Some(int_expr(0));
            }
            _ => {}
        }
    }
    if matches!(&lhs.kind, ExprKind::Int(-1)) && op == BinOp::Shr && is_pure_init(rhs) {
        return Some(int_expr(-1));
    }
    if matches!(&rhs.kind, ExprKind::Int(1)) && op == BinOp::Mul {
        return Some(lhs.clone());
    }
    if matches!(&lhs.kind, ExprKind::Int(1)) && op == BinOp::Mul {
        return Some(rhs.clone());
    }
    if *ty == IrType::I32
        && let Some(folded) = fold_i32_mask_subsumed_or(op, lhs, rhs)
    {
        return Some(folded);
    }
    if *ty == IrType::I32
        && let Some(folded) = fold_nested_bit_const(op, lhs, rhs)
    {
        return Some(folded);
    }
    if *ty == IrType::I32
        && let Some(folded) = fold_i32_bit_absorption(op, lhs, rhs)
    {
        return Some(folded);
    }
    if *ty == IrType::I32
        && let Some(folded) = fold_i32_demorgan(op, lhs, rhs, ty)
    {
        return Some(folded);
    }
    if *ty == IrType::I32
        && let Some(folded) = fold_nested_shift(op, lhs, rhs, ty)
    {
        return Some(folded);
    }
    if matches!(&rhs.kind, ExprKind::Int(-1)) && op == BinOp::BitAnd {
        return Some(lhs.clone());
    }
    if matches!(&lhs.kind, ExprKind::Int(-1)) && op == BinOp::BitAnd {
        return Some(rhs.clone());
    }
    if matches!(&rhs.kind, ExprKind::Int(-1)) && op == BinOp::BitOr && is_pure_init(lhs) {
        return Some(int_expr(-1));
    }
    if matches!(&lhs.kind, ExprKind::Int(-1)) && op == BinOp::BitOr && is_pure_init(rhs) {
        return Some(int_expr(-1));
    }
    if *ty == IrType::I32
        && let Some(folded) = fold_nested_i32_arith(op, lhs, rhs)
    {
        return Some(folded);
    }
    if op == BinOp::Mul && *ty == IrType::I32 {
        if let ExprKind::Int(n) = &rhs.kind
            && let Some(shift) = pow2_shift(*n)
        {
            return Some(shift_expr(BinOp::Shl, lhs, shift));
        }
        if let ExprKind::Int(n) = &lhs.kind
            && let Some(shift) = pow2_shift(*n)
        {
            return Some(shift_expr(BinOp::Shl, rhs, shift));
        }
        if matches!(&rhs.kind, ExprKind::Int(-1)) {
            return Some(fold_un(UnOp::Neg, lhs.clone(), IrType::I32));
        }
        if matches!(&lhs.kind, ExprKind::Int(-1)) {
            return Some(fold_un(UnOp::Neg, rhs.clone(), IrType::I32));
        }
    }
    None
}

/// Folds `(x & c1) | c2` to `c2` when every bit set in `c1` is set in `c2`.
fn fold_i32_mask_subsumed_or(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr) -> Option<TypedExpr> {
    if op != BinOp::BitOr {
        return None;
    }
    let (inner, c2) = if let Some(c2) = int_const_i32(rhs) {
        (lhs, c2)
    } else {
        (rhs, int_const_i32(lhs)?)
    };
    let ExprKind::Bin {
        op: BinOp::BitAnd,
        lhs: a,
        rhs: b,
    } = &inner.kind
    else {
        return None;
    };
    if a.ty != IrType::I32 || b.ty != IrType::I32 {
        return None;
    }
    let (base, c1) = match (int_const_i32(b), int_const_i32(a)) {
        (Some(c1), _) => (a, c1),
        (_, Some(c1)) => (b, c1),
        _ => return None,
    };
    if (c1 | c2) == c2 && is_pure_init(base) {
        return Some(int_expr(c2));
    }
    None
}

fn fold_nested_bit_const(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr) -> Option<TypedExpr> {
    if !matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor) {
        return None;
    }
    let ExprKind::Int(c2) = &rhs.kind else {
        return None;
    };
    let ExprKind::Bin {
        op: inner_op,
        lhs: base,
        rhs: c1_expr,
    } = &lhs.kind
    else {
        return None;
    };
    if *inner_op != op || base.ty != IrType::I32 || c1_expr.ty != IrType::I32 {
        return None;
    }
    let ExprKind::Int(c1) = &c1_expr.kind else {
        return None;
    };
    let combined = match op {
        BinOp::BitAnd => *c1 & *c2,
        BinOp::BitOr => *c1 | *c2,
        BinOp::BitXor => *c1 ^ *c2,
        _ => return None,
    };
    let rebuilt = TypedExpr {
        ty: IrType::I32,
        kind: ExprKind::Bin {
            op,
            lhs: base.clone(),
            rhs: Box::new(int_expr(combined)),
        },
    };
    Some(fold_expr(rebuilt))
}

/// Folds pure I32 duplicate-operand masks, XOR cancellation, and masked absorption.
fn fold_i32_bit_absorption(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr) -> Option<TypedExpr> {
    if !matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor) {
        return None;
    }
    let ExprKind::Bin {
        op: inner_op,
        lhs: a,
        rhs: b,
    } = &lhs.kind
    else {
        return None;
    };
    if a.ty != IrType::I32 || b.ty != IrType::I32 {
        return None;
    }
    if *inner_op == op
        && matches!(op, BinOp::BitAnd | BinOp::BitOr)
        && ((rhs == a.as_ref() && is_pure_init(a)) || (rhs == b.as_ref() && is_pure_init(b)))
    {
        return Some(lhs.clone());
    }
    if *inner_op == op && op == BinOp::BitXor {
        if rhs == a.as_ref() && is_pure_init(a) {
            return Some((**b).clone());
        }
        if rhs == b.as_ref() && is_pure_init(b) {
            return Some((**a).clone());
        }
    }
    let absorbs = matches!(
        (*inner_op, op),
        (BinOp::BitAnd, BinOp::BitOr) | (BinOp::BitOr, BinOp::BitAnd)
    );
    if absorbs {
        if rhs == a.as_ref() && is_pure_init(a) && is_pure_init(b) {
            return Some((**a).clone());
        }
        if rhs == b.as_ref() && is_pure_init(a) && is_pure_init(b) {
            return Some((**b).clone());
        }
    }
    None
}

/// Folds I32 double-complement De Morgan products without reordering operands.
fn fold_i32_demorgan(
    op: BinOp,
    lhs: &TypedExpr,
    rhs: &TypedExpr,
    ty: &IrType,
) -> Option<TypedExpr> {
    if *ty != IrType::I32 || lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
        return None;
    }
    if !matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor) {
        return None;
    }
    let (
        ExprKind::Un {
            op: UnOp::BitNot,
            val: a,
        },
        ExprKind::Un {
            op: UnOp::BitNot,
            val: b,
        },
    ) = (&lhs.kind, &rhs.kind)
    else {
        return None;
    };
    if a.ty != IrType::I32 || b.ty != IrType::I32 {
        return None;
    }
    let inner_op = match op {
        BinOp::BitAnd => BinOp::BitOr,
        BinOp::BitOr => BinOp::BitAnd,
        _ => BinOp::BitXor,
    };
    let inner = TypedExpr {
        ty: IrType::I32,
        kind: ExprKind::Bin {
            op: inner_op,
            lhs: a.clone(),
            rhs: b.clone(),
        },
    };
    if op == BinOp::BitXor {
        return Some(fold_expr(inner));
    }
    let negated = TypedExpr {
        ty: IrType::I32,
        kind: ExprKind::Un {
            op: UnOp::BitNot,
            val: Box::new(inner),
        },
    };
    Some(fold_expr(negated))
}

/// Rewrites I32 equality chains like `(x + c1) === c2` to `x === (c2 - c1)`.
fn fold_i32_cmp_normalize(
    op: BinOp,
    lhs: &TypedExpr,
    rhs: &TypedExpr,
    ty: &IrType,
) -> Option<TypedExpr> {
    if *ty != IrType::Bool || lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
        return None;
    }
    if !matches!(
        op,
        BinOp::Eq | BinOp::StrictEq | BinOp::NotEq | BinOp::StrictNotEq
    ) {
        return None;
    }
    let (nested, c2) = match (&lhs.kind, &rhs.kind) {
        (_, ExprKind::Int(c2)) => (lhs, *c2),
        (ExprKind::Int(c2), _) => (rhs, *c2),
        _ => return None,
    };
    let ExprKind::Bin {
        op: inner_op,
        lhs: inner_lhs,
        rhs: inner_rhs,
    } = &nested.kind
    else {
        return None;
    };
    if inner_lhs.ty != IrType::I32 || inner_rhs.ty != IrType::I32 {
        return None;
    }
    let (base, c1) = match *inner_op {
        BinOp::Add | BinOp::BitXor => match (&inner_lhs.kind, &inner_rhs.kind) {
            (_, ExprKind::Int(c1)) => (inner_lhs.as_ref(), *c1),
            (ExprKind::Int(c1), _) => (inner_rhs.as_ref(), *c1),
            _ => return None,
        },
        BinOp::Sub => {
            let ExprKind::Int(c1) = &inner_rhs.kind else {
                return None;
            };
            (inner_lhs.as_ref(), *c1)
        }
        _ => return None,
    };
    let folded = match *inner_op {
        BinOp::Add => c2.wrapping_sub(c1),
        BinOp::Sub => c2.wrapping_add(c1),
        _ => c1 ^ c2,
    };
    Some(fold_bin(op, base.clone(), int_expr(folded), IrType::Bool))
}

/// Extracts the operand of an I32 negation, requiring matching I32 types.
fn neg_i32_operand(expr: &TypedExpr) -> Option<&TypedExpr> {
    if expr.ty != IrType::I32 {
        return None;
    }
    let ExprKind::Un { op: UnOp::Neg, val } = &expr.kind else {
        return None;
    };
    (val.ty == IrType::I32).then_some(val.as_ref())
}

/// Folds I32 add/sub with negated operands; reorders `(-x) + y` only when pure.
fn fold_neg_i32_arith(
    op: BinOp,
    lhs: &TypedExpr,
    rhs: &TypedExpr,
    ty: &IrType,
) -> Option<TypedExpr> {
    if *ty != IrType::I32 || lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
        return None;
    }
    match op {
        BinOp::Add => fold_neg_i32_add(lhs, rhs),
        BinOp::Sub => {
            let y = neg_i32_operand(rhs)?;
            Some(fold_expr(i32_bin(BinOp::Add, lhs.clone(), y.clone())))
        }
        _ => None,
    }
}

fn fold_neg_i32_add(lhs: &TypedExpr, rhs: &TypedExpr) -> Option<TypedExpr> {
    if let Some(y) = neg_i32_operand(rhs) {
        let rebuilt = i32_bin(BinOp::Sub, lhs.clone(), y.clone());
        return Some(fold_expr(rebuilt));
    }
    let x = neg_i32_operand(lhs)?;
    if !is_pure_init(x) || !is_pure_init(rhs) {
        return None;
    }
    let rebuilt = i32_bin(BinOp::Sub, rhs.clone(), x.clone());
    Some(fold_expr(rebuilt))
}

/// Folds I32 equality of negated operands; wrapping negation is a bijection.
fn fold_neg_i32_eq(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr, ty: &IrType) -> Option<TypedExpr> {
    if *ty != IrType::Bool || lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
        return None;
    }
    if !matches!(
        op,
        BinOp::Eq | BinOp::StrictEq | BinOp::NotEq | BinOp::StrictNotEq
    ) {
        return None;
    }
    if let (Some(x), Some(y)) = (neg_i32_operand(lhs), neg_i32_operand(rhs)) {
        return Some(fold_bin(op, x.clone(), y.clone(), ty.clone()));
    }
    let (operand, constant) = match (neg_i32_operand(lhs), neg_i32_operand(rhs)) {
        (Some(x), None) => (x, int_const_i32(rhs)?),
        (None, Some(y)) => (y, int_const_i32(lhs)?),
        _ => return None,
    };
    let folded = int_expr(constant.wrapping_neg());
    Some(fold_bin(op, operand.clone(), folded, ty.clone()))
}

/// Folds nested same-op I32 constant shifts when the summed count stays below 32.
fn fold_nested_shift(
    op: BinOp,
    lhs: &TypedExpr,
    rhs: &TypedExpr,
    ty: &IrType,
) -> Option<TypedExpr> {
    if *ty != IrType::I32 || lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
        return None;
    }
    if !matches!(op, BinOp::Shl | BinOp::Shr | BinOp::Ushr) {
        return None;
    }
    let ExprKind::Int(k2) = &rhs.kind else {
        return None;
    };
    if !(0..32).contains(k2) {
        return None;
    }
    let ExprKind::Bin {
        op: inner_op,
        lhs: base,
        rhs: k1_expr,
    } = &lhs.kind
    else {
        return None;
    };
    if *inner_op != op || base.ty != IrType::I32 || k1_expr.ty != IrType::I32 {
        return None;
    }
    let ExprKind::Int(k1) = &k1_expr.kind else {
        return None;
    };
    if !(0..32).contains(k1) {
        return None;
    }
    let total = *k1 + *k2;
    if total >= 32 {
        return None;
    }
    Some(shift_expr(op, base, total as u32))
}

fn int_const_i32(expr: &TypedExpr) -> Option<i32> {
    match &expr.kind {
        ExprKind::Int(n) if expr.ty == IrType::I32 => Some(*n),
        _ => None,
    }
}

/// Splits `base op const` (or `const op base`) for proven I32 `+`, `-`, `*`.
fn split_i32_const_chain(expr: &TypedExpr) -> Option<(TypedExpr, BinOp, i32)> {
    if expr.ty != IrType::I32 {
        return None;
    }
    let ExprKind::Bin { op, lhs, rhs } = &expr.kind else {
        return None;
    };
    if lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
        return None;
    }
    match *op {
        BinOp::Add | BinOp::Mul => {
            if let Some(c) = int_const_i32(rhs) {
                return Some((lhs.as_ref().clone(), *op, c));
            }
            let c = int_const_i32(lhs)?;
            Some((rhs.as_ref().clone(), *op, c))
        }
        BinOp::Sub => {
            let c = int_const_i32(rhs)?;
            Some((lhs.as_ref().clone(), *op, c))
        }
        _ => None,
    }
}

/// Combines `((x inner_op c1) outer_op c2)` in wrapping I32 arithmetic.
fn combine_i32_consts(outer: BinOp, inner: BinOp, c1: i32, c2: i32) -> Option<(BinOp, i32)> {
    match (outer, inner) {
        (BinOp::Add, BinOp::Add) => Some((BinOp::Add, c1.wrapping_add(c2))),
        (BinOp::Add, BinOp::Sub) => Some((BinOp::Add, c2.wrapping_sub(c1))),
        (BinOp::Sub, BinOp::Add) => Some((BinOp::Add, c1.wrapping_sub(c2))),
        (BinOp::Sub, BinOp::Sub) => Some((BinOp::Sub, c1.wrapping_add(c2))),
        (BinOp::Mul, BinOp::Mul) => Some((BinOp::Mul, c1.wrapping_mul(c2))),
        _ => None,
    }
}

/// Reassociates nested I32 constant `+`, `-`, `*`; F64 is not associative.
fn fold_nested_i32_arith(op: BinOp, lhs: &TypedExpr, rhs: &TypedExpr) -> Option<TypedExpr> {
    if lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
        return None;
    }
    let (outer_const, inner_expr) = match op {
        BinOp::Add | BinOp::Mul => {
            if let Some(c2) = int_const_i32(rhs) {
                (c2, lhs)
            } else {
                (int_const_i32(lhs)?, rhs)
            }
        }
        BinOp::Sub => (int_const_i32(rhs)?, lhs),
        _ => return None,
    };
    let (base, inner_op, c1) = split_i32_const_chain(inner_expr)?;
    let (new_op, combined) = combine_i32_consts(op, inner_op, c1, outer_const)?;
    let rebuilt = TypedExpr {
        ty: IrType::I32,
        kind: ExprKind::Bin {
            op: new_op,
            lhs: Box::new(base),
            rhs: Box::new(int_expr(combined)),
        },
    };
    Some(fold_expr(rebuilt))
}

fn pow2_shift(n: i32) -> Option<u32> {
    (n > 1 && (n & (n - 1)) == 0).then_some(n.trailing_zeros())
}

fn shift_expr(op: BinOp, base: &TypedExpr, shift: u32) -> TypedExpr {
    if shift < 32
        && let ExprKind::Bin {
            op: inner_op,
            lhs,
            rhs,
        } = &base.kind
        && *inner_op == op
        && lhs.ty == IrType::I32
        && rhs.ty == IrType::I32
        && let ExprKind::Int(k1) = &rhs.kind
        && (0..32).contains(k1)
        && (*k1 as u32) + shift < 32
    {
        return shift_expr(op, lhs, (*k1 as u32) + shift);
    }
    TypedExpr {
        ty: IrType::I32,
        kind: ExprKind::Bin {
            op,
            lhs: Box::new(base.clone()),
            rhs: Box::new(int_expr(shift as i32)),
        },
    }
}

fn is_int_or_bool(ty: &IrType) -> bool {
    matches!(ty, IrType::I32 | IrType::Bool)
}

/// Inverts I32 pairs for all compares; Bool only for equality, never ordering or F64 NaN.
fn may_invert_cmp(op: BinOp, lhs_ty: &IrType, rhs_ty: &IrType) -> bool {
    match op {
        BinOp::Eq | BinOp::NotEq | BinOp::StrictEq | BinOp::StrictNotEq => {
            lhs_ty == rhs_ty && is_int_or_bool(lhs_ty)
        }
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            *lhs_ty == IrType::I32 && *rhs_ty == IrType::I32
        }
        _ => false,
    }
}

fn fold_un(op: UnOp, val: TypedExpr, ty: IrType) -> TypedExpr {
    match (op, &val.kind) {
        (UnOp::Neg, ExprKind::Int(n)) => return int_expr(n.wrapping_neg()),
        (UnOp::Neg, ExprKind::Float(f)) => {
            return TypedExpr {
                ty,
                kind: ExprKind::Float(-*f),
            };
        }
        (UnOp::BitNot, ExprKind::Int(n)) => return int_expr(!*n),
        (UnOp::BitNot, ExprKind::Bool(b)) => return int_expr(!i32::from(*b)),
        (UnOp::Not, ExprKind::Bool(b)) => return bool_expr(!*b),
        (UnOp::Not, ExprKind::Int(n)) => return bool_expr(*n == 0),
        (UnOp::Not, ExprKind::Float(f)) => return bool_expr(*f == 0.0 || f.is_nan()),
        _ => {}
    }
    if op == UnOp::Not
        && let ExprKind::Bin { op: bop, lhs, rhs } = &val.kind
        && may_invert_cmp(*bop, &lhs.ty, &rhs.ty)
        && let Some(inv) = invert_i32_cmp(*bop)
    {
        return TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Bin {
                op: inv,
                lhs: lhs.clone(),
                rhs: rhs.clone(),
            },
        };
    }
    if op == UnOp::Not
        && let ExprKind::Un {
            op: UnOp::Not,
            val: inner,
        } = &val.kind
        && inner.ty == IrType::Bool
    {
        return (**inner).clone();
    }
    if op == UnOp::Neg
        && val.ty == ty
        && matches!(&ty, IrType::I32 | IrType::F64)
        && let ExprKind::Un {
            op: UnOp::Neg,
            val: inner,
        } = &val.kind
        && inner.ty == ty
    {
        return (**inner).clone();
    }
    if op == UnOp::BitNot
        && ty == IrType::I32
        && val.ty == IrType::I32
        && let ExprKind::Un {
            op: UnOp::BitNot,
            val: inner,
        } = &val.kind
        && inner.ty == IrType::I32
    {
        return (**inner).clone();
    }
    TypedExpr {
        ty,
        kind: ExprKind::Un {
            op,
            val: Box::new(val),
        },
    }
}

/// Inverts only I32/Bool comparisons; NaN makes f64 comparison inversion unsound.
fn invert_i32_cmp(op: BinOp) -> Option<BinOp> {
    Some(match op {
        BinOp::Lt => BinOp::Ge,
        BinOp::Le => BinOp::Gt,
        BinOp::Gt => BinOp::Le,
        BinOp::Ge => BinOp::Lt,
        BinOp::Eq => BinOp::NotEq,
        BinOp::NotEq => BinOp::Eq,
        BinOp::StrictEq => BinOp::StrictNotEq,
        BinOp::StrictNotEq => BinOp::StrictEq,
        _ => return None,
    })
}

fn int_expr(n: i32) -> TypedExpr {
    TypedExpr {
        ty: IrType::I32,
        kind: ExprKind::Int(n),
    }
}

fn bool_expr(b: bool) -> TypedExpr {
    TypedExpr {
        ty: IrType::Bool,
        kind: ExprKind::Bool(b),
    }
}

fn i32_bin(op: BinOp, lhs: TypedExpr, rhs: TypedExpr) -> TypedExpr {
    TypedExpr {
        ty: IrType::I32,
        kind: ExprKind::Bin {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
    }
}

fn f64_add(lhs: TypedExpr, rhs: TypedExpr) -> TypedExpr {
    TypedExpr {
        ty: IrType::F64,
        kind: ExprKind::Bin {
            op: BinOp::Add,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
    }
}

fn collect_struct_lets(stmts: &[TypedStmt], out: &mut FxHashMap<u32, ShapeId>) {
    for s in stmts {
        match s {
            TypedStmt::Let {
                slot,
                init:
                    TypedExpr {
                        kind: ExprKind::StructNew { shape, .. },
                        ..
                    },
                ..
            } => {
                out.insert(*slot, *shape);
            }
            TypedStmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_struct_lets(then_body, out);
                collect_struct_lets(else_body, out);
            }
            TypedStmt::While { body, .. } => collect_struct_lets(body, out),
            _ => {}
        }
    }
}

fn scan_struct_escapes(
    stmts: &[TypedStmt],
    cands: &FxHashMap<u32, ShapeId>,
    escaped: &mut FxHashMap<u32, bool>,
) {
    for s in stmts {
        match s {
            TypedStmt::Let { init, .. } => scan_expr_escapes(init, cands, escaped),
            TypedStmt::Assign { slot, val } => {
                if cands.contains_key(slot) {
                    escaped.insert(*slot, true);
                }
                scan_expr_escapes(val, cands, escaped);
            }
            TypedStmt::ArraySet { idx, val, .. } => {
                scan_expr_escapes(idx, cands, escaped);
                scan_expr_escapes(val, cands, escaped);
            }
            TypedStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                scan_expr_escapes(cond, cands, escaped);
                scan_struct_escapes(then_body, cands, escaped);
                scan_struct_escapes(else_body, cands, escaped);
            }
            TypedStmt::While { cond, body } => {
                scan_expr_escapes(cond, cands, escaped);
                scan_struct_escapes(body, cands, escaped);
            }
            TypedStmt::Return(Some(e)) | TypedStmt::Expr(e) => {
                scan_expr_escapes(e, cands, escaped);
            }
            TypedStmt::Return(None) => {}
        }
    }
}

fn scan_expr_escapes(
    expr: &TypedExpr,
    cands: &FxHashMap<u32, ShapeId>,
    escaped: &mut FxHashMap<u32, bool>,
) {
    match &expr.kind {
        ExprKind::Local(slot) if cands.contains_key(slot) => {
            escaped.insert(*slot, true);
        }
        ExprKind::StructGet { obj, .. } => {
            if !matches!(obj.kind, ExprKind::Local(slot) if cands.contains_key(&slot)) {
                scan_expr_escapes(obj, cands, escaped);
            }
        }
        ExprKind::Bin { lhs, rhs, .. } => {
            scan_expr_escapes(lhs, cands, escaped);
            scan_expr_escapes(rhs, cands, escaped);
        }
        ExprKind::Un { val, .. }
        | ExprKind::TypedArrayNew { len: val, .. }
        | ExprKind::TypedArrayLen { arr: val, .. }
        | ExprKind::StrLen(val) => scan_expr_escapes(val, cands, escaped),
        ExprKind::TypedArrayGet { arr, idx, .. } | ExprKind::StrCharCodeAt { s: arr, idx } => {
            scan_expr_escapes(arr, cands, escaped);
            scan_expr_escapes(idx, cands, escaped);
        }
        ExprKind::StructNew { fields, .. }
        | ExprKind::CallDirect { args: fields, .. }
        | ExprKind::CallIntrinsic { args: fields, .. } => {
            for f in fields {
                scan_expr_escapes(f, cands, escaped);
            }
        }
        _ => {}
    }
}

fn rewrite_stmts(stmts: Vec<TypedStmt>, repls: &FxHashMap<u32, Vec<u32>>) -> Vec<TypedStmt> {
    let mut out = Vec::with_capacity(stmts.len());
    for s in stmts {
        match s {
            TypedStmt::Let { slot, ty, init } => {
                if let Some(fslots) = repls.get(&slot)
                    && let ExprKind::StructNew { fields, .. } = init.kind
                {
                    for (fslot, fexpr) in fslots.iter().zip(fields) {
                        let init = rewrite_expr(fexpr, repls);
                        let fty = init.ty.clone();
                        out.push(TypedStmt::Let {
                            slot: *fslot,
                            ty: fty,
                            init,
                        });
                    }
                    continue;
                }
                out.push(TypedStmt::Let {
                    slot,
                    ty,
                    init: rewrite_expr(init, repls),
                });
            }
            TypedStmt::Assign { slot, val } => out.push(TypedStmt::Assign {
                slot,
                val: rewrite_expr(val, repls),
            }),
            TypedStmt::ArraySet {
                arr_slot,
                kind,
                idx,
                val,
            } => out.push(TypedStmt::ArraySet {
                arr_slot,
                kind,
                idx: rewrite_expr(idx, repls),
                val: rewrite_expr(val, repls),
            }),
            TypedStmt::If {
                cond,
                then_body,
                else_body,
            } => out.push(TypedStmt::If {
                cond: rewrite_expr(cond, repls),
                then_body: rewrite_stmts(then_body, repls),
                else_body: rewrite_stmts(else_body, repls),
            }),
            TypedStmt::While { cond, body } => out.push(TypedStmt::While {
                cond: rewrite_expr(cond, repls),
                body: rewrite_stmts(body, repls),
            }),
            TypedStmt::Return(e) => {
                out.push(TypedStmt::Return(e.map(|x| rewrite_expr(x, repls))));
            }
            TypedStmt::Expr(e) => out.push(TypedStmt::Expr(rewrite_expr(e, repls))),
        }
    }
    out
}

fn rewrite_expr(expr: TypedExpr, repls: &FxHashMap<u32, Vec<u32>>) -> TypedExpr {
    let ty = expr.ty;
    let kind = match expr.kind {
        ExprKind::StructGet {
            obj,
            shape,
            field_idx,
        } => {
            if let ExprKind::Local(slot) = obj.kind
                && let Some(fslots) = repls.get(&slot)
                && let Some(&fslot) = fslots.get(field_idx as usize)
            {
                return TypedExpr {
                    ty,
                    kind: ExprKind::Local(fslot),
                };
            }
            ExprKind::StructGet {
                obj: Box::new(rewrite_expr(*obj, repls)),
                shape,
                field_idx,
            }
        }
        ExprKind::Bin { op, lhs, rhs } => ExprKind::Bin {
            op,
            lhs: Box::new(rewrite_expr(*lhs, repls)),
            rhs: Box::new(rewrite_expr(*rhs, repls)),
        },
        ExprKind::Un { op, val } => ExprKind::Un {
            op,
            val: Box::new(rewrite_expr(*val, repls)),
        },
        ExprKind::StructNew { shape, fields } => ExprKind::StructNew {
            shape,
            fields: fields.into_iter().map(|f| rewrite_expr(f, repls)).collect(),
        },
        ExprKind::TypedArrayNew { kind, len } => ExprKind::TypedArrayNew {
            kind,
            len: Box::new(rewrite_expr(*len, repls)),
        },
        ExprKind::TypedArrayGet { arr, kind, idx } => ExprKind::TypedArrayGet {
            arr: Box::new(rewrite_expr(*arr, repls)),
            kind,
            idx: Box::new(rewrite_expr(*idx, repls)),
        },
        ExprKind::TypedArrayLen { arr, kind } => ExprKind::TypedArrayLen {
            arr: Box::new(rewrite_expr(*arr, repls)),
            kind,
        },
        ExprKind::StrLen(s) => ExprKind::StrLen(Box::new(rewrite_expr(*s, repls))),
        ExprKind::StrCharCodeAt { s, idx } => ExprKind::StrCharCodeAt {
            s: Box::new(rewrite_expr(*s, repls)),
            idx: Box::new(rewrite_expr(*idx, repls)),
        },
        ExprKind::CallDirect { callee, args } => ExprKind::CallDirect {
            callee,
            args: args.into_iter().map(|a| rewrite_expr(a, repls)).collect(),
        },
        ExprKind::CallIntrinsic { name, args } => ExprKind::CallIntrinsic {
            name,
            args: args.into_iter().map(|a| rewrite_expr(a, repls)).collect(),
        },
        other => other,
    };
    TypedExpr { ty, kind }
}

struct Parser<'a> {
    toks: Vec<String>,
    pos: usize,
    slots: FxHashMap<String, u32>,
    locals: Vec<IrType>,
    ctx: &'a HirContext<'a>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&str> {
        self.toks.get(self.pos).map(String::as_str)
    }

    fn peek_at(&self, offset: usize) -> Option<&str> {
        self.toks.get(self.pos + offset).map(String::as_str)
    }

    fn next(&mut self) -> Option<String> {
        let t = self.toks.get(self.pos)?.clone();
        self.pos += 1;
        Some(t)
    }

    fn eat(&mut self, want: &str) -> bool {
        if self.peek() == Some(want) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_stmt_list(&mut self, stop: Option<&str>) -> Option<Vec<TypedStmt>> {
        let mut out = Vec::new();
        while let Some(tok) = self.peek() {
            if stop == Some(tok) {
                break;
            }
            if tok == ";" {
                self.pos += 1;
                continue;
            }
            out.push(self.parse_stmt()?);
        }
        Some(out)
    }

    fn parse_block(&mut self) -> Option<Vec<TypedStmt>> {
        if !self.eat("{") {
            return None;
        }
        let stmts = self.parse_stmt_list(Some("}"))?;
        if !self.eat("}") {
            return None;
        }
        Some(stmts)
    }

    fn parse_stmt(&mut self) -> Option<TypedStmt> {
        match self.peek()? {
            "let" | "const" | "var" => self.parse_let(),
            "return" => self.parse_return(),
            "if" => self.parse_if(),
            "while" => self.parse_while(),
            "for" => self.parse_for(),
            _ => self.parse_assign_or_expr_stmt(),
        }
    }

    fn parse_let(&mut self) -> Option<TypedStmt> {
        self.pos += 1;
        let name = self.next()?;
        if !self.eat("=") {
            return None;
        }
        let init = self.parse_expr()?;
        self.eat(";");
        let slot = self.locals.len() as u32;
        self.locals.push(init.ty.clone());
        self.slots.insert(name, slot);
        Some(TypedStmt::Let {
            slot,
            ty: init.ty.clone(),
            init,
        })
    }

    fn parse_return(&mut self) -> Option<TypedStmt> {
        self.pos += 1;
        if self.eat(";") || self.peek() == Some("}") {
            return Some(TypedStmt::Return(None));
        }
        let val = self.parse_expr()?;
        self.eat(";");
        Some(TypedStmt::Return(Some(val)))
    }

    fn parse_if(&mut self) -> Option<TypedStmt> {
        self.pos += 1;
        if !self.eat("(") {
            return None;
        }
        let cond = self.parse_expr()?;
        if !self.eat(")") {
            return None;
        }
        let then_body = self.parse_block()?;
        let else_body = if self.eat("else") {
            if self.peek() == Some("if") {
                vec![self.parse_if()?]
            } else {
                self.parse_block()?
            }
        } else {
            Vec::new()
        };
        Some(TypedStmt::If {
            cond,
            then_body,
            else_body,
        })
    }

    fn parse_while(&mut self) -> Option<TypedStmt> {
        self.pos += 1;
        if !self.eat("(") {
            return None;
        }
        let cond = self.parse_expr()?;
        if !self.eat(")") {
            return None;
        }
        let body = self.parse_block()?;
        Some(TypedStmt::While { cond, body })
    }

    fn parse_for(&mut self) -> Option<TypedStmt> {
        self.pos += 1;
        if !self.eat("(") {
            return None;
        }
        let init = self.parse_let()?;
        let cond = self.parse_expr()?;
        if !self.eat(";") {
            return None;
        }
        let step = self.parse_assign_or_expr_stmt()?;
        if !self.eat(")") {
            return None;
        }
        let mut body = self.parse_block()?;
        body.push(step);
        // Desugar `for (init; cond; step) { body }` into `{ init; while (cond) { body; step; } }`.
        Some(TypedStmt::If {
            cond: TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Bool(true),
            },
            then_body: vec![init, TypedStmt::While { cond, body }],
            else_body: Vec::new(),
        })
    }

    fn parse_assign_or_expr_stmt(&mut self) -> Option<TypedStmt> {
        if let Some(name) = self.peek().map(str::to_owned)
            && let Some(&slot) = self.slots.get(&name)
        {
            let next = self.peek_at(1);
            if next == Some("=") {
                self.pos += 2;
                let val = self.parse_expr()?;
                self.eat(";");
                return Some(TypedStmt::Assign { slot, val });
            }
            if next == Some("++") {
                self.pos += 2;
                self.eat(";");
                let ty = self.locals[slot as usize].clone();
                let one = if ty == IrType::I32 {
                    TypedExpr {
                        ty: IrType::I32,
                        kind: ExprKind::Int(1),
                    }
                } else {
                    TypedExpr {
                        ty: IrType::F64,
                        kind: ExprKind::Float(1.0),
                    }
                };
                return Some(TypedStmt::Assign {
                    slot,
                    val: TypedExpr {
                        ty: ty.clone(),
                        kind: ExprKind::Bin {
                            op: BinOp::Add,
                            lhs: Box::new(TypedExpr {
                                ty,
                                kind: ExprKind::Local(slot),
                            }),
                            rhs: Box::new(one),
                        },
                    },
                });
            }
            if next == Some("[")
                && let IrType::TypedArray(kind) = self.locals[slot as usize]
            {
                let saved = self.pos;
                self.pos += 2;
                if let Some(idx) = self.parse_expr()
                    && self.eat("]")
                    && self.eat("=")
                    && let Some(val) = self.parse_expr()
                {
                    self.eat(";");
                    return Some(TypedStmt::ArraySet {
                        arr_slot: slot,
                        kind,
                        idx,
                        val,
                    });
                }
                self.pos = saved;
            }
        }
        let expr = self.parse_expr()?;
        self.eat(";");
        Some(TypedStmt::Expr(expr))
    }

    fn parse_expr(&mut self) -> Option<TypedExpr> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_and()?;
        while self.eat("||") {
            let rhs = self.parse_and()?;
            lhs = TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Bin {
                    op: BinOp::BitOr,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_bitor()?;
        while self.eat("&&") {
            let rhs = self.parse_bitor()?;
            lhs = TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Bin {
                    op: BinOp::BitAnd,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_bitor(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_bitxor()?;
        while self.eat("|") {
            let rhs = self.parse_bitxor()?;
            lhs = TypedExpr {
                ty: IrType::I32,
                kind: ExprKind::Bin {
                    op: BinOp::BitOr,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_bitxor(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_bitand()?;
        while self.eat("^") {
            let rhs = self.parse_bitand()?;
            lhs = TypedExpr {
                ty: IrType::I32,
                kind: ExprKind::Bin {
                    op: BinOp::BitXor,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_bitand(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_eq()?;
        while self.eat("&") {
            let rhs = self.parse_eq()?;
            lhs = TypedExpr {
                ty: IrType::I32,
                kind: ExprKind::Bin {
                    op: BinOp::BitAnd,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_eq(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_rel()?;
        while let Some(op) = match self.peek() {
            Some("===") => Some(BinOp::StrictEq),
            Some("!==") => Some(BinOp::StrictNotEq),
            _ => None,
        } {
            self.pos += 1;
            let rhs = self.parse_rel()?;
            lhs = TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_rel(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_shift()?;
        while let Some(op) = match self.peek() {
            Some("<") => Some(BinOp::Lt),
            Some("<=") => Some(BinOp::Le),
            Some(">") => Some(BinOp::Gt),
            Some(">=") => Some(BinOp::Ge),
            _ => None,
        } {
            self.pos += 1;
            let rhs = self.parse_shift()?;
            lhs = TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_shift(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_add()?;
        while let Some(op) = match self.peek() {
            Some("<<") => Some(BinOp::Shl),
            Some(">>") => Some(BinOp::Shr),
            Some(">>>") => Some(BinOp::Ushr),
            _ => None,
        } {
            self.pos += 1;
            let rhs = self.parse_add()?;
            lhs = TypedExpr {
                ty: IrType::I32,
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_mul()?;
        while let Some(op) = match self.peek() {
            Some("+") => Some(BinOp::Add),
            Some("-") => Some(BinOp::Sub),
            _ => None,
        } {
            self.pos += 1;
            let rhs = self.parse_mul()?;
            let ty = if lhs.ty == IrType::I32 && rhs.ty == IrType::I32 {
                IrType::I32
            } else {
                IrType::F64
            };
            lhs = TypedExpr {
                ty,
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<TypedExpr> {
        let mut lhs = self.parse_unary()?;
        while let Some(op) = match self.peek() {
            Some("*") => Some(BinOp::Mul),
            Some("/") => Some(BinOp::Div),
            Some("%") => Some(BinOp::Mod),
            _ => None,
        } {
            self.pos += 1;
            let rhs = self.parse_unary()?;
            let ty = if lhs.ty == IrType::I32 && rhs.ty == IrType::I32 && op != BinOp::Div {
                IrType::I32
            } else {
                IrType::F64
            };
            lhs = TypedExpr {
                ty,
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<TypedExpr> {
        if self.eat("-") {
            let val = self.parse_unary()?;
            let ty = val.ty.clone();
            return Some(TypedExpr {
                ty,
                kind: ExprKind::Un {
                    op: UnOp::Neg,
                    val: Box::new(val),
                },
            });
        }
        if self.eat("!") {
            let val = self.parse_unary()?;
            return Some(TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Un {
                    op: UnOp::Not,
                    val: Box::new(val),
                },
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Option<TypedExpr> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(".") {
                let prop = self.next()?;
                if self.peek() == Some("(") {
                    let args = self.parse_call_args()?;
                    expr = self.lower_method_call(expr, &prop, args)?;
                    continue;
                }
                expr = self.lower_prop_get(expr, &prop)?;
                continue;
            }
            if self.eat("[") {
                let idx = self.parse_expr()?;
                if !self.eat("]") {
                    return None;
                }
                let IrType::TypedArray(kind) = expr.ty else {
                    return None;
                };
                expr = TypedExpr {
                    ty: kind.elem_type(),
                    kind: ExprKind::TypedArrayGet {
                        arr: Box::new(expr),
                        kind,
                        idx: Box::new(idx),
                    },
                };
                continue;
            }
            break;
        }
        Some(expr)
    }

    fn lower_method_call(
        &self,
        recv: TypedExpr,
        prop: &str,
        args: Vec<TypedExpr>,
    ) -> Option<TypedExpr> {
        if recv.ty == IrType::Str && prop == "charCodeAt" && args.len() == 1 {
            return Some(TypedExpr {
                ty: IrType::I32,
                kind: ExprKind::StrCharCodeAt {
                    s: Box::new(recv),
                    idx: Box::new(args.into_iter().next()?),
                },
            });
        }
        None
    }

    fn lower_prop_get(&self, recv: TypedExpr, prop: &str) -> Option<TypedExpr> {
        if prop == "length" {
            if recv.ty == IrType::Str {
                return Some(TypedExpr {
                    ty: IrType::I32,
                    kind: ExprKind::StrLen(Box::new(recv)),
                });
            }
            if let IrType::TypedArray(kind) = recv.ty {
                return Some(TypedExpr {
                    ty: IrType::I32,
                    kind: ExprKind::TypedArrayLen {
                        arr: Box::new(recv),
                        kind,
                    },
                });
            }
        }
        if let IrType::Struct(name) = &recv.ty
            && let Some(&sid) = self.ctx.shape_by_name.get(name)
        {
            let shape = &self.ctx.shapes[sid.0 as usize];
            if !shape.closed {
                return None;
            }
            let (idx, (_, fty)) = shape
                .fields
                .iter()
                .enumerate()
                .find(|(_, (k, _))| k == prop)?;
            return Some(TypedExpr {
                ty: fty.clone(),
                kind: ExprKind::StructGet {
                    obj: Box::new(recv),
                    shape: sid,
                    field_idx: idx as u32,
                },
            });
        }
        None
    }

    fn parse_primary(&mut self) -> Option<TypedExpr> {
        let tok = self.peek()?.to_owned();
        if tok == "(" {
            self.pos += 1;
            let inner = self.parse_expr()?;
            if !self.eat(")") {
                return None;
            }
            return Some(inner);
        }
        if tok == "{" {
            return self.parse_object_literal();
        }
        if tok == "new" {
            self.pos += 1;
            let ctor = self.next()?;
            let kind = TypedArrayKind::from_name(&ctor)?;
            let args = self.parse_call_args()?;
            if args.len() != 1 {
                return None;
            }
            return Some(TypedExpr {
                ty: IrType::TypedArray(kind),
                kind: ExprKind::TypedArrayNew {
                    kind,
                    len: Box::new(args.into_iter().next()?),
                },
            });
        }
        if tok == "true" || tok == "false" {
            self.pos += 1;
            return Some(TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Bool(tok == "true"),
            });
        }
        if tok == "Math" && self.peek_at(1) == Some(".") {
            self.pos += 2;
            let method = self.next()?;
            let args = self.parse_call_args()?;
            let ty = if method == "imul" {
                IrType::I32
            } else {
                IrType::F64
            };
            return Some(TypedExpr {
                ty,
                kind: ExprKind::CallIntrinsic {
                    name: format!("Math.{method}"),
                    args,
                },
            });
        }
        if tok.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
            if tok.contains('.') {
                let f: f64 = tok.parse().ok()?;
                return Some(TypedExpr {
                    ty: IrType::F64,
                    kind: ExprKind::Float(f),
                });
            }
            let n: i32 = tok.parse().ok()?;
            return Some(TypedExpr {
                ty: IrType::I32,
                kind: ExprKind::Int(n),
            });
        }
        if let Some(&slot) = self.slots.get(&tok) {
            self.pos += 1;
            return Some(TypedExpr {
                ty: self.locals[slot as usize].clone(),
                kind: ExprKind::Local(slot),
            });
        }
        if self.peek_at(1) == Some("(")
            && let Some((fn_id, ret)) = self.ctx.fn_sigs.get(&tok).cloned()
        {
            self.pos += 1;
            let args = self.parse_call_args()?;
            return Some(TypedExpr {
                ty: ret,
                kind: ExprKind::CallDirect {
                    callee: fn_id,
                    args,
                },
            });
        }
        None
    }

    fn parse_object_literal(&mut self) -> Option<TypedExpr> {
        self.pos += 1;
        let mut entries: Vec<(String, TypedExpr)> = Vec::new();
        while let Some(tok) = self.peek() {
            if tok == "}" {
                self.pos += 1;
                break;
            }
            let key = self.next()?;
            if !self.eat(":") {
                return None;
            }
            let val = self.parse_expr()?;
            entries.push((key, val));
            self.eat(",");
        }
        let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
        let shape = self.ctx.shapes.iter().find(|s| {
            s.closed
                && s.fields.len() == keys.len()
                && s.fields
                    .iter()
                    .zip(&keys)
                    .all(|((f, _), k)| f.as_str() == *k)
        })?;
        Some(TypedExpr {
            ty: IrType::Struct(shape.name.clone()),
            kind: ExprKind::StructNew {
                shape: shape.id,
                fields: entries.into_iter().map(|(_, v)| v).collect(),
            },
        })
    }

    fn parse_call_args(&mut self) -> Option<Vec<TypedExpr>> {
        if !self.eat("(") {
            return None;
        }
        let mut args = Vec::new();
        while self.peek() != Some(")") {
            args.push(self.parse_expr()?);
            if !self.eat(",") {
                break;
            }
        }
        if !self.eat(")") {
            return None;
        }
        Some(args)
    }
}

fn lex_body(src: &str) -> Vec<String> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i].is_ascii_alphabetic() || b[i] == b'_' || b[i] == b'$' {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                i += 1;
            }
            out.push(src[s..i].to_owned());
            continue;
        }
        if b[i].is_ascii_digit() {
            let s = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            out.push(src[s..i].to_owned());
            continue;
        }
        let rem = &src[i..];
        let multi = [
            "===", "!==", "<=", ">=", ">>>", "<<", ">>", "&&", "||", "++", "--",
        ]
        .iter()
        .find(|op| rem.starts_with(**op));
        if let Some(op) = multi {
            out.push((*op).to_owned());
            i += op.len();
            continue;
        }
        out.push(src[i..i + 1].to_owned());
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::FnId;
    use crate::types::{ShapeDef, ShapeId};
    use rustc_hash::FxHashMap;

    fn lower(src: &str, params: &[(&str, IrType)]) -> TypedBody {
        let shapes: Vec<ShapeDef> = Vec::new();
        let shape_by_name: FxHashMap<String, ShapeId> = FxHashMap::default();
        let fn_sigs: FxHashMap<String, (FnId, IrType)> = FxHashMap::default();
        let ctx = HirContext {
            shapes: &shapes,
            shape_by_name: &shape_by_name,
            fn_sigs: &fn_sigs,
        };
        let owned: Vec<(String, IrType)> = params
            .iter()
            .map(|(n, ty)| ((*n).to_owned(), ty.clone()))
            .collect();
        lower_body(src, &owned, &ctx).expect("lower body")
    }

    fn neg_i32(val: TypedExpr) -> TypedExpr {
        TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Un {
                op: UnOp::Neg,
                val: Box::new(val),
            },
        }
    }

    #[test]
    fn unwraps_for_desugar_if_true_and_folds_i32_bit_or_zero() {
        let body = lower(
            "let h = 1; for (let i = 0; i < 4; i++) { h = (h + 2) | 0; } return h;",
            &[],
        );
        assert!(
            !body.stmts.iter().any(|s| matches!(s, TypedStmt::If { .. })),
            "for-desugar `if (true)` should be flattened"
        );
        let mut saw_while = false;
        for s in &body.stmts {
            let TypedStmt::While { body, .. } = s else {
                continue;
            };
            saw_while = true;
            let Some(TypedStmt::Assign { val, .. }) = body.first() else {
                panic!("expected loop assignment");
            };
            assert!(
                matches!(&val.kind, ExprKind::Bin { op: BinOp::Add, .. }),
                "`({{i32 expr}}) | 0` should fold to the i32 expression"
            );
        }
        assert!(saw_while, "expected desugared while loop");
    }

    #[test]
    fn folds_int_constants_and_constant_conditions() {
        let expr = lower("return 2 * 3 + 1;", &[]);
        let Some(TypedStmt::Return(Some(ret))) = expr.stmts.first() else {
            panic!("expected folded return");
        };
        assert!(matches!(&ret.kind, ExprKind::Int(7)));

        let body = lower(
            "let a = 2 * 3 + 1; if (false) { return 1; } return !(a < 8);",
            &[],
        );
        assert_eq!(body.stmts.len(), 1);
        let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Bool(false)));
    }

    #[test]
    fn folds_unary_constants_and_handles_min_and_negative_zero() {
        let int_min = lower("return -(2147483647 + 1);", &[]);
        let Some(TypedStmt::Return(Some(expr))) = int_min.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&expr.kind, ExprKind::Int(v) if *v == i32::MIN));

        let neg_zero = lower("return -0.0;", &[]);
        let Some(TypedStmt::Return(Some(expr))) = neg_zero.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&expr.kind, ExprKind::Float(v) if *v == 0.0 && v.is_sign_negative()));

        let not_int = lower("return !5;", &[]);
        let Some(TypedStmt::Return(Some(expr))) = not_int.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&expr.kind, ExprKind::Bool(false)));

        let not_zero = lower("return !0;", &[]);
        let Some(TypedStmt::Return(Some(expr))) = not_zero.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&expr.kind, ExprKind::Bool(true)));

        let not_float = fold_un(
            UnOp::Not,
            TypedExpr {
                ty: IrType::F64,
                kind: ExprKind::Float(-0.0),
            },
            IrType::Bool,
        );
        assert!(matches!(&not_float.kind, ExprKind::Bool(true)));

        let not_nan = fold_un(
            UnOp::Not,
            TypedExpr {
                ty: IrType::F64,
                kind: ExprKind::Float(f64::NAN),
            },
            IrType::Bool,
        );
        assert!(matches!(&not_nan.kind, ExprKind::Bool(true)));

        let bitnot_bool = fold_un(
            UnOp::BitNot,
            TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Bool(true),
            },
            IrType::I32,
        );
        assert!(matches!(&bitnot_bool.kind, ExprKind::Int(-2)));
    }

    #[test]
    fn prunes_constant_i32_if_branches() {
        let falsy = lower("if (0) { return 1; } else { return 2; } return 5;", &[]);
        assert_eq!(falsy.stmts.len(), 2);
        let Some(TypedStmt::Return(Some(first))) = falsy.stmts.first() else {
            panic!("expected pruned if");
        };
        assert!(matches!(&first.kind, ExprKind::Int(2)));

        let truthy = lower("if (3) { return 3; } else { return 4; } return 5;", &[]);
        assert_eq!(truthy.stmts.len(), 2);
        let Some(TypedStmt::Return(Some(first))) = truthy.stmts.first() else {
            panic!("expected pruned if");
        };
        assert!(matches!(&first.kind, ExprKind::Int(3)));
    }

    #[test]
    fn propagates_immutable_top_level_constants() {
        let body = lower("let k = 10; return x + k;", &[("x", IrType::I32)]);
        assert!(
            !body
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { .. }))
        );
        let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(
            &ret.kind,
            ExprKind::Bin { op: BinOp::Add, lhs, rhs }
                if matches!(&lhs.kind, ExprKind::Local(0))
                    && matches!(&rhs.kind, ExprKind::Int(10))
        ));

        let chained = lower("let a = 4; let b = a + 1; return b;", &[]);
        assert!(
            !chained
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { .. }))
        );
        let Some(TypedStmt::Return(Some(ret))) = chained.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Int(5)));
    }

    #[test]
    fn does_not_propagate_local_reassigned_in_loop() {
        let body = lower(
            "let k = 1; let i = 0; while (i < 2) { k = 2; i = i + 1; } return k;",
            &[],
        );
        assert!(
            body.stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::While { .. })),
            "loop must remain"
        );
        let Some(TypedStmt::Return(Some(ret))) = body.stmts.last() else {
            panic!("expected return");
        };
        assert!(
            matches!(&ret.kind, ExprKind::Local(0)),
            "reassigned loop local must not propagate: {ret:?}"
        );
    }

    #[test]
    fn folds_safe_not_and_f64_doubling_only() {
        let body = lower(
            "let x = 3; x = x | 0; x = x * 1; x = x & -1; return !(x < 8);",
            &[],
        );
        let mut assigns = Vec::new();
        for s in &body.stmts {
            if let TypedStmt::Assign { val, .. } = s {
                assigns.push(val);
            }
        }
        assert_eq!(assigns.len(), 3);
        assert!(matches!(&assigns[0].kind, ExprKind::Local(_)));
        assert!(matches!(&assigns[1].kind, ExprKind::Local(_)));
        assert!(matches!(&assigns[2].kind, ExprKind::Local(_)));
        let Some(TypedStmt::Return(Some(ret))) = body.stmts.last() else {
            panic!("expected return");
        };
        match &ret.kind {
            ExprKind::Bin { op, lhs, rhs } => {
                assert_eq!(*op, BinOp::Ge);
                assert!(matches!(&lhs.kind, ExprKind::Local(_)));
                assert!(matches!(&rhs.kind, ExprKind::Int(8)));
            }
            other => panic!("expected inverted comparison, got {other:?}"),
        }
        let fbody = lower("return 2.0 * x;", &[("x", IrType::F64)]);
        let Some(TypedStmt::Return(Some(ex))) = fbody.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ex.kind, ExprKind::Bin { op: BinOp::Add, .. }));
        assert!(matches!(
            &ex.kind,
            ExprKind::Bin { lhs, rhs, .. }
                if matches!(&lhs.kind, ExprKind::Local(0))
                    && matches!(&rhs.kind, ExprKind::Local(0))
        ));
    }

    #[test]
    fn leaves_f64_comparison_inversion_untouched_for_nan() {
        let body = lower("return !(x < 1.0);", &[("x", IrType::F64)]);
        let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Un { op: UnOp::Not, .. }));
    }

    #[test]
    fn folds_i32_identities() {
        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        for op in [BinOp::Shl, BinOp::Shr, BinOp::Ushr] {
            let folded = fold_bin(op, x.clone(), int_expr(0), IrType::I32);
            assert!(matches!(&folded.kind, ExprKind::Local(0)));
        }
        let masked = fold_bin(BinOp::BitAnd, int_expr(-1), x.clone(), IrType::I32);
        assert!(matches!(&masked.kind, ExprKind::Local(0)));
        let masked_rhs = fold_bin(BinOp::BitAnd, x.clone(), int_expr(-1), IrType::I32);
        assert!(matches!(&masked_rhs.kind, ExprKind::Local(0)));
        let or_neg_rhs = fold_bin(BinOp::BitOr, x.clone(), int_expr(-1), IrType::I32);
        assert!(matches!(&or_neg_rhs.kind, ExprKind::Int(-1)));
        let or_neg_lhs = fold_bin(BinOp::BitOr, int_expr(-1), x.clone(), IrType::I32);
        assert!(matches!(&or_neg_lhs.kind, ExprKind::Int(-1)));
        let zero_and_rhs = fold_bin(BinOp::BitAnd, x.clone(), int_expr(0), IrType::I32);
        assert!(matches!(&zero_and_rhs.kind, ExprKind::Int(0)));
        let zero_and_lhs = fold_bin(BinOp::BitAnd, int_expr(0), x, IrType::I32);
        assert!(matches!(&zero_and_lhs.kind, ExprKind::Int(0)));

        for src in [
            "let a = 0; a = x + 0; return a;",
            "let a = 0; a = 0 + x; return a;",
            "let a = 0; a = x - 0; return a;",
            "let a = 0; a = x * 1; return a;",
            "let a = 0; a = 1 * x; return a;",
            "let a = 0; a = x | 0; return a;",
            "let a = 0; a = 0 | x; return a;",
            "let a = 0; a = x ^ 0; return a;",
            "let a = 0; a = 0 ^ x; return a;",
            "let a = 0; a = x & -1; return a;",
            "let a = 0; a = -1 & x; return a;",
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.last() else {
                panic!("expected return for {src}");
            };
            assert!(
                ret.ty == IrType::I32 && matches!(&ret.kind, ExprKind::Local(0)),
                "identity must fold to x for {src}: {:?}",
                body.stmts
            );
        }
    }

    #[test]
    fn folds_same_local_i32_and_bool_identities() {
        for src in [
            "let a = 0; a = x - x; return a;",
            "let a = 0; a = x ^ x; return a;",
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.last() else {
                panic!("expected return for {src}");
            };
            assert!(
                ret.ty == IrType::I32 && matches!(&ret.kind, ExprKind::Int(0)),
                "expected 0 for {src}: {:?}",
                body.stmts
            );
        }
        for src in [
            "let a = 0; a = x & x; return a;",
            "let a = 0; a = x | x; return a;",
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.last() else {
                panic!("expected return for {src}");
            };
            assert!(
                ret.ty == IrType::I32 && matches!(&ret.kind, ExprKind::Local(0)),
                "expected x for {src}: {:?}",
                body.stmts
            );
        }
        for (src, want) in [
            ("let b = false; b = x === x; return b;", true),
            ("let b = false; b = x !== x; return b;", false),
            ("let b = false; b = x < x; return b;", false),
            ("let b = false; b = x > x; return b;", false),
            ("let b = false; b = x <= x; return b;", true),
            ("let b = false; b = x >= x; return b;", true),
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.last() else {
                panic!("expected return for {src}");
            };
            assert!(
                ret.ty == IrType::Bool && matches!(&ret.kind, ExprKind::Bool(v) if *v == want),
                "expected {want} for {src}: {:?}",
                body.stmts
            );
        }

        let and = lower(
            "let t = false; t = b & b; return t;",
            &[("b", IrType::Bool)],
        );
        let Some(TypedStmt::Return(Some(ret))) = and.stmts.last() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Local(0)));
        let xor = lower(
            "let t = false; t = b ^ b; return t;",
            &[("b", IrType::Bool)],
        );
        let Some(TypedStmt::Return(Some(ret))) = xor.stmts.last() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Int(0)));
    }

    #[test]
    fn folds_i32_extrema_and_self_order_comparisons() {
        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        for (op, bound, expected) in [
            (BinOp::Lt, i32::MIN, false),
            (BinOp::Ge, i32::MIN, true),
            (BinOp::Gt, i32::MAX, false),
            (BinOp::Le, i32::MAX, true),
        ] {
            let folded = fold_bin(op, x.clone(), int_expr(bound), IrType::Bool);
            assert!(
                matches!(&folded.kind, ExprKind::Bool(v) if *v == expected),
                "x {op:?} {bound} should fold to {expected}: {folded:?}"
            );
        }
        for (op, bound, expected) in [
            (BinOp::Gt, i32::MIN, false),
            (BinOp::Le, i32::MIN, true),
            (BinOp::Lt, i32::MAX, false),
            (BinOp::Ge, i32::MAX, true),
        ] {
            let folded = fold_bin(op, int_expr(bound), x.clone(), IrType::Bool);
            assert!(
                matches!(&folded.kind, ExprKind::Bool(v) if *v == expected),
                "{bound} {op:?} x should fold to {expected}: {folded:?}"
            );
        }
        for (op, expected) in [
            (BinOp::Lt, false),
            (BinOp::Gt, false),
            (BinOp::Le, true),
            (BinOp::Ge, true),
        ] {
            let folded = fold_bin(op, x.clone(), x.clone(), IrType::Bool);
            assert!(
                matches!(&folded.kind, ExprKind::Bool(v) if *v == expected),
                "x {op:?} x should fold to {expected}: {folded:?}"
            );
        }
        let fx = TypedExpr {
            ty: IrType::F64,
            kind: ExprKind::Local(0),
        };
        for op in [BinOp::Lt, BinOp::Le, BinOp::Gt, BinOp::Ge] {
            let self_cmp = fold_bin(op, fx.clone(), fx.clone(), IrType::Bool);
            assert!(
                matches!(&self_cmp.kind, ExprKind::Bin { .. }),
                "f64 x {op:?} x must not fold for NaN: {self_cmp:?}"
            );
            let max_cmp = fold_bin(op, fx.clone(), int_expr(i32::MAX), IrType::Bool);
            assert!(
                matches!(&max_cmp.kind, ExprKind::Bin { .. }),
                "f64 x {op:?} i32::MAX must not fold: {max_cmp:?}"
            );
        }
        let impure = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::CallDirect {
                callee: FnId(0),
                args: Vec::new(),
            },
        };
        let impure_rhs = fold_bin(BinOp::Le, impure.clone(), int_expr(i32::MAX), IrType::Bool);
        assert!(
            matches!(&impure_rhs.kind, ExprKind::Bin { .. }),
            "impure f() <= i32::MAX must not fold: {impure_rhs:?}"
        );
        let impure_lhs = fold_bin(BinOp::Gt, int_expr(i32::MIN), impure, IrType::Bool);
        assert!(
            matches!(&impure_lhs.kind, ExprKind::Bin { .. }),
            "impure i32::MIN > f() must not fold: {impure_lhs:?}"
        );
        let body = lower("return x <= 2147483647;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Bool(true)));
    }

    #[test]
    fn folds_pure_i32_self_identities_and_keeps_impure_operands() {
        let compound = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Bin {
                op: BinOp::Add,
                lhs: Box::new(TypedExpr {
                    ty: IrType::I32,
                    kind: ExprKind::Local(0),
                }),
                rhs: Box::new(int_expr(1)),
            },
        };
        let sub = fold_bin(BinOp::Sub, compound.clone(), compound.clone(), IrType::I32);
        assert!(matches!(&sub.kind, ExprKind::Int(0)));
        let xor = fold_bin(
            BinOp::BitXor,
            compound.clone(),
            compound.clone(),
            IrType::I32,
        );
        assert!(matches!(&xor.kind, ExprKind::Int(0)));
        let and = fold_bin(
            BinOp::BitAnd,
            compound.clone(),
            compound.clone(),
            IrType::I32,
        );
        assert_eq!(and.kind, compound.kind);
        let or = fold_bin(
            BinOp::BitOr,
            compound.clone(),
            compound.clone(),
            IrType::I32,
        );
        assert_eq!(or.kind, compound.kind);
        let eq = fold_bin(
            BinOp::StrictEq,
            compound.clone(),
            compound.clone(),
            IrType::Bool,
        );
        assert!(matches!(&eq.kind, ExprKind::Bool(true)));
        let ne = fold_bin(
            BinOp::StrictNotEq,
            compound.clone(),
            compound.clone(),
            IrType::Bool,
        );
        assert!(matches!(&ne.kind, ExprKind::Bool(false)));
        let and_zero = fold_bin(BinOp::BitAnd, compound.clone(), int_expr(0), IrType::I32);
        assert!(matches!(&and_zero.kind, ExprKind::Int(0)));
        let zero_and = fold_bin(BinOp::BitAnd, int_expr(0), compound.clone(), IrType::I32);
        assert!(matches!(&zero_and.kind, ExprKind::Int(0)));
        let or_neg = fold_bin(BinOp::BitOr, compound.clone(), int_expr(-1), IrType::I32);
        assert!(matches!(&or_neg.kind, ExprKind::Int(-1)));
        let neg_or = fold_bin(BinOp::BitOr, int_expr(-1), compound, IrType::I32);
        assert!(matches!(&neg_or.kind, ExprKind::Int(-1)));

        let impure = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::CallIntrinsic {
                name: "Math.imul".to_owned(),
                args: vec![
                    TypedExpr {
                        ty: IrType::I32,
                        kind: ExprKind::Local(0),
                    },
                    int_expr(1),
                ],
            },
        };
        for folded in [
            fold_bin(BinOp::BitAnd, impure.clone(), int_expr(0), IrType::I32),
            fold_bin(BinOp::BitAnd, int_expr(0), impure.clone(), IrType::I32),
            fold_bin(BinOp::BitOr, impure.clone(), int_expr(-1), IrType::I32),
            fold_bin(BinOp::Sub, impure.clone(), impure.clone(), IrType::I32),
            fold_bin(BinOp::BitXor, impure.clone(), impure.clone(), IrType::I32),
            fold_bin(
                BinOp::StrictEq,
                impure.clone(),
                impure.clone(),
                IrType::Bool,
            ),
        ] {
            assert!(
                matches!(&folded.kind, ExprKind::Bin { .. }),
                "impure operand must keep the bin: {folded:?}"
            );
        }

        for src in [
            "return Math.imul(n, 1) & 0;",
            "return 0 & Math.imul(n, 1);",
            "return Math.imul(n, 1) | -1;",
            "return -1 | Math.imul(n, 1);",
            "return Math.imul(n, 1) - Math.imul(n, 1);",
            "return Math.imul(n, 1) === Math.imul(n, 1);",
        ] {
            let body = lower(src, &[("n", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Bin { .. }),
                "impure lhs must not fold {src}: {ret:?}"
            );
            assert!(
                format!("{:?}", body.stmts).contains("CallIntrinsic"),
                "impure call must not be dropped for {src}: {:?}",
                body.stmts
            );
        }
    }

    #[test]
    fn leaves_f64_identities_unfolded() {
        for (src, want) in [
            ("x = x - x;", BinOp::Sub),
            ("x = x === x;", BinOp::StrictEq),
            ("x = x !== x;", BinOp::StrictNotEq),
            ("x = x + 0.0;", BinOp::Add),
            ("x = x & x;", BinOp::BitAnd),
        ] {
            let body = lower(src, &[("x", IrType::F64)]);
            let Some(TypedStmt::Assign { val, .. }) = body.stmts.first() else {
                panic!("expected assign for {src}");
            };
            assert!(
                matches!(&val.kind, ExprKind::Bin { op, .. } if *op == want),
                "F64 must not fold {src}: {val:?}"
            );
        }
    }

    #[test]
    fn folds_pure_same_operand_i32_and_bool_but_keeps_f64_and_calls() {
        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        for (op, expected) in [
            (BinOp::Sub, ExprKind::Int(0)),
            (BinOp::BitXor, ExprKind::Int(0)),
        ] {
            let folded = fold_bin(op, x.clone(), x.clone(), IrType::I32);
            assert_eq!(folded.kind, expected, "unexpected I32 fold for {op:?}");
        }
        for op in [BinOp::BitAnd, BinOp::BitOr] {
            let folded = fold_bin(op, x.clone(), x.clone(), IrType::I32);
            assert!(matches!(&folded.kind, ExprKind::Local(0)));
        }
        for (op, expected) in [
            (BinOp::Eq, true),
            (BinOp::StrictEq, true),
            (BinOp::Le, true),
            (BinOp::Ge, true),
            (BinOp::NotEq, false),
            (BinOp::StrictNotEq, false),
            (BinOp::Lt, false),
            (BinOp::Gt, false),
        ] {
            let folded = fold_bin(op, x.clone(), x.clone(), IrType::Bool);
            assert!(
                matches!(&folded.kind, ExprKind::Bool(v) if *v == expected),
                "unexpected I32 self-compare {op:?}: {folded:?}"
            );
        }
        let b = TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Local(1),
        };
        for (op, expected) in [
            (BinOp::Eq, true),
            (BinOp::StrictEq, true),
            (BinOp::NotEq, false),
            (BinOp::StrictNotEq, false),
        ] {
            let folded = fold_bin(op, b.clone(), b.clone(), IrType::Bool);
            assert!(
                matches!(&folded.kind, ExprKind::Bool(v) if *v == expected),
                "unexpected Bool self-compare {op:?}: {folded:?}"
            );
        }
        let fx = TypedExpr {
            ty: IrType::F64,
            kind: ExprKind::Local(2),
        };
        for (op, ty) in [
            (BinOp::Eq, IrType::Bool),
            (BinOp::StrictEq, IrType::Bool),
            (BinOp::Sub, IrType::F64),
        ] {
            let folded = fold_bin(op, fx.clone(), fx.clone(), ty);
            assert!(
                matches!(&folded.kind, ExprKind::Bin { .. }),
                "F64 self-op {op:?} must not fold for NaN: {folded:?}"
            );
        }
        let call = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::CallDirect {
                callee: FnId(0),
                args: Vec::new(),
            },
        };
        let folded = fold_bin(BinOp::Sub, call.clone(), call, IrType::I32);
        assert!(
            matches!(&folded.kind, ExprKind::Bin { .. }),
            "impure call() - call() must not fold: {folded:?}"
        );
    }

    #[test]
    fn prunes_dead_statements_after_return() {
        let body = lower("return 1; x = 2; return x;", &[("x", IrType::I32)]);
        assert_eq!(body.stmts.len(), 1);
        let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Int(1)));

        let body = lower(
            "if (x) { return 1; x = 2; } else { while (x) { return 3; x = 4; } x = 5; } \
             while (x) { return 6; x = 7; }",
            &[("x", IrType::I32)],
        );
        assert_eq!(body.stmts.len(), 4);
        let Some(TypedStmt::If {
            then_body,
            else_body,
            ..
        }) = body.stmts.first()
        else {
            panic!("expected if");
        };
        assert_eq!(then_body.len(), 1);
        assert!(matches!(then_body.first(), Some(TypedStmt::Return(_))));
        assert!(else_body.is_empty());
        let Some(TypedStmt::While {
            body: else_loop, ..
        }) = body.stmts.get(1)
        else {
            panic!("expected lifted else loop");
        };
        assert_eq!(else_loop.len(), 1);
        assert!(matches!(else_loop.first(), Some(TypedStmt::Return(_))));
        let Some(TypedStmt::While {
            body: loop_body, ..
        }) = body.stmts.get(3)
        else {
            panic!("expected outer loop");
        };
        assert_eq!(loop_body.len(), 1);
        assert!(matches!(loop_body.first(), Some(TypedStmt::Return(_))));
    }

    #[test]
    fn propagates_immutable_local_copies_and_drops_the_copy() {
        let body = lower("let y = x; return y + 1;", &[("x", IrType::I32)]);
        assert_eq!(
            body.stmts.len(),
            1,
            "copy let should be dropped: {:?}",
            body.stmts
        );
        let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(
            &ret.kind,
            ExprKind::Bin { op: BinOp::Add, lhs, rhs }
                if matches!(&lhs.kind, ExprKind::Local(0))
                    && matches!(&rhs.kind, ExprKind::Int(1))
        ));

        let chained = lower(
            "let a = x + 1; let y = a; return y + 2;",
            &[("x", IrType::I32)],
        );
        assert_eq!(
            chained.stmts.len(),
            2,
            "only y copy should be dropped: {:?}",
            chained.stmts
        );
        let Some(TypedStmt::Return(Some(ret))) = chained.stmts.last() else {
            panic!("expected return");
        };
        assert!(matches!(
            &ret.kind,
            ExprKind::Bin { op: BinOp::Add, lhs, .. }
                if matches!(&lhs.kind, ExprKind::Local(1))
        ));
    }

    #[test]
    fn does_not_propagate_local_copy_when_source_or_copy_mutates() {
        let mutated_source = lower("let y = x; x = 2; return y;", &[("x", IrType::I32)]);
        assert!(
            mutated_source
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { .. })),
            "mutated source must block copy propagation: {:?}",
            mutated_source.stmts
        );
        let source_read = mutated_source.stmts.iter().any(|s| match s {
            TypedStmt::Return(Some(expr)) => matches!(&expr.kind, ExprKind::Local(1)),
            _ => false,
        });
        assert!(
            source_read,
            "read of y must remain: {:?}",
            mutated_source.stmts
        );

        let mutated_copy = lower("let y = x; y = 2; return y;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = mutated_copy.stmts.first() else {
            panic!("expected return: {:?}", mutated_copy.stmts);
        };
        assert!(
            matches!(&ret.kind, ExprKind::Int(2)),
            "reassigned copy must not propagate x: {:?}",
            mutated_copy.stmts
        );

        let loop_mutation = lower(
            "let y = x; while (c) { x = 1; } return y;",
            &[("x", IrType::I32), ("c", IrType::I32)],
        );
        assert!(
            loop_mutation
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { .. })),
            "loop-mutated source must block copy propagation: {:?}",
            loop_mutation.stmts
        );
    }

    #[test]
    fn strength_reduces_i32_pow2_mul_to_shl_only() {
        for (src, want) in [
            ("return x * 2;", 1),
            ("return x * 4;", 2),
            ("return 8 * x;", 3),
            ("return 1073741824 * x;", 30),
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(
                    &ret.kind,
                    ExprKind::Bin { op: BinOp::Shl, lhs, rhs }
                        if matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(v) if *v == want)
                ),
                "expected shl by {want}: {ret:?}"
            );
        }
        for src in ["return x * 3;", "return x * -2;", "return x * 6;"] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Bin { op: BinOp::Mul, .. }),
                "non-power-of-two {src} must stay mul: {ret:?}"
            );
        }
        let f64 = lower("return x * 4.0;", &[("x", IrType::F64)]);
        let Some(TypedStmt::Return(Some(ret))) = f64.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&ret.kind, ExprKind::Bin { op: BinOp::Mul, .. }) && ret.ty == IrType::F64,
            "f64 mul must not strength-reduce: {ret:?}"
        );
    }

    #[test]
    fn cascades_nested_i32_pow2_mul_shifts_and_keeps_negative_controls() {
        for (src, want) in [
            ("return x * 8;", 3),
            ("return 16 * x;", 4),
            ("return (x * 4) * 8;", 5),
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(
                    &ret.kind,
                    ExprKind::Bin { op: BinOp::Shl, lhs, rhs }
                        if matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(v) if *v == want)
                ),
                "expected shl by {want} for {src}: {ret:?}"
            );
        }
        let six = lower("return x * 6;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(six_ret))) = six.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&six_ret.kind, ExprKind::Bin { op: BinOp::Mul, .. }),
            "x * 6 must stay mul: {six_ret:?}"
        );
        let f64 = lower("return y * 8.0;", &[("y", IrType::F64)]);
        let Some(TypedStmt::Return(Some(f64_ret))) = f64.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&f64_ret.kind, ExprKind::Bin { op: BinOp::Mul, .. })
                && f64_ret.ty == IrType::F64,
            "f64 y * 8.0 must stay mul: {f64_ret:?}"
        );
    }

    #[test]
    fn inverts_i32_and_bool_not_comparisons_but_not_f64_nan() {
        for (src, want) in [
            ("return !(x === 1);", BinOp::StrictNotEq),
            ("return !(x !== 1);", BinOp::StrictEq),
            ("return !(x < 1);", BinOp::Ge),
            ("return !(x <= 1);", BinOp::Gt),
            ("return !(x > 1);", BinOp::Le),
            ("return !(x >= 1);", BinOp::Lt),
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Bin { op, .. } if *op == want),
                "expected {want:?} for {src}: {ret:?}"
            );
        }

        let bool_cmp = lower(
            "return !(b === c);",
            &[("b", IrType::Bool), ("c", IrType::Bool)],
        );
        let Some(TypedStmt::Return(Some(ret))) = bool_cmp.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(
            &ret.kind,
            ExprKind::Bin {
                op: BinOp::StrictNotEq,
                ..
            }
        ));

        let double_bool = lower("return !!b;", &[("b", IrType::Bool)]);
        let Some(TypedStmt::Return(Some(ret))) = double_bool.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Local(0)));

        let double_f64 = lower("return !!x;", &[("x", IrType::F64)]);
        let Some(TypedStmt::Return(Some(ret))) = double_f64.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Un { op: UnOp::Not, .. }));

        let nan_cmp = TypedExpr {
            ty: IrType::F64,
            kind: ExprKind::Bin {
                op: BinOp::Lt,
                lhs: Box::new(TypedExpr {
                    ty: IrType::F64,
                    kind: ExprKind::Float(f64::NAN),
                }),
                rhs: Box::new(TypedExpr {
                    ty: IrType::F64,
                    kind: ExprKind::Float(1.0),
                }),
            },
        };
        let negated = fold_un(UnOp::Not, nan_cmp, IrType::Bool);
        assert!(matches!(&negated.kind, ExprKind::Un { op: UnOp::Not, .. }));
    }

    #[test]
    fn fold_un_inverts_compares_only_for_airtight_operand_types() {
        let local = |slot: u32, ty: IrType| TypedExpr {
            ty,
            kind: ExprKind::Local(slot),
        };
        let not_cmp = |op: BinOp, ty: IrType| {
            let cmp = TypedExpr {
                ty: IrType::Bool,
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(local(0, ty.clone())),
                    rhs: Box::new(local(1, ty)),
                },
            };
            fold_un(UnOp::Not, cmp, IrType::Bool)
        };
        for (op, want) in [
            (BinOp::Lt, BinOp::Ge),
            (BinOp::Le, BinOp::Gt),
            (BinOp::Gt, BinOp::Le),
            (BinOp::Ge, BinOp::Lt),
            (BinOp::Eq, BinOp::NotEq),
            (BinOp::NotEq, BinOp::Eq),
            (BinOp::StrictEq, BinOp::StrictNotEq),
            (BinOp::StrictNotEq, BinOp::StrictEq),
        ] {
            let folded = not_cmp(op, IrType::I32);
            assert!(
                matches!(&folded.kind, ExprKind::Bin { op, .. } if *op == want),
                "expected {want:?} for !({op:?}) on I32: {folded:?}"
            );
        }
        let bool_eq = not_cmp(BinOp::StrictEq, IrType::Bool);
        assert!(
            matches!(
                &bool_eq.kind,
                ExprKind::Bin {
                    op: BinOp::StrictNotEq,
                    ..
                }
            ),
            "expected !== for !(a === b) on Bool: {bool_eq:?}"
        );
        for op in [BinOp::Lt, BinOp::Le, BinOp::Gt, BinOp::Ge] {
            let kept = not_cmp(op, IrType::Bool);
            assert!(
                matches!(&kept.kind, ExprKind::Un { op: UnOp::Not, .. }),
                "Bool ordering {op:?} must not invert: {kept:?}"
            );
        }
        let f64_lt = not_cmp(BinOp::Lt, IrType::F64);
        assert!(
            matches!(&f64_lt.kind, ExprKind::Un { op: UnOp::Not, .. }),
            "!(f1 < f2) on F64 must keep NOT: {f64_lt:?}"
        );
        assert!(
            !matches!(&f64_lt.kind, ExprKind::Bin { op: BinOp::Ge, .. }),
            "F64 NaN negative control folded to ge: {f64_lt:?}"
        );
    }

    #[test]
    fn folds_i32_div_mod_by_one_and_nested_bitwise_constants() {
        let div = lower("return x / 1;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = div.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Local(0)));

        let rem = lower("return x % 1;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = rem.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Int(0)));

        for (src, want) in [
            ("return x / 1.0;", BinOp::Div),
            ("return x % 1.0;", BinOp::Mod),
        ] {
            let body = lower(src, &[("x", IrType::F64)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Bin { op, .. } if *op == want),
                "F64 must not fold {src}: {ret:?}"
            );
        }

        for (src, want_op, want_c) in [
            ("return (x & 255) & 15;", BinOp::BitAnd, 15),
            ("return (x | 16) | 3;", BinOp::BitOr, 19),
            ("return (x ^ 16) ^ 3;", BinOp::BitXor, 19),
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(
                    &ret.kind,
                    ExprKind::Bin { op, lhs, rhs }
                        if *op == want_op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(c) if *c == want_c)
                ),
                "expected folded {want_op:?} by {want_c} for {src}: {ret:?}"
            );
        }
    }

    #[test]
    fn eliminates_dead_pure_lets_but_keeps_impure_initializers() {
        let dead = lower(
            "let a = x + 1; let b = a * 2; return 0;",
            &[("x", IrType::I32)],
        );
        assert!(
            !dead
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { .. })),
            "dead pure lets should be dropped: {:?}",
            dead.stmts
        );
        assert_eq!(dead.stmts.len(), 1);

        let read = lower("let a = x + 1; return a;", &[("x", IrType::I32)]);
        assert!(
            read.stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { .. }))
        );

        let written = lower(
            "let a = x + 1; if (x) { a = x + 2; } return 0;",
            &[("x", IrType::I32)],
        );
        assert!(
            written
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { .. })),
            "reassigned slot must keep its Let: {:?}",
            written.stmts
        );

        for src in [
            "let a = x % 0; return 0;",
            "let a = x % y; return 0;",
            "let a = new Int32Array(x); return 0;",
        ] {
            let body = lower(src, &[("x", IrType::I32), ("y", IrType::I32)]);
            assert!(
                body.stmts
                    .iter()
                    .any(|s| matches!(s, TypedStmt::Let { .. })),
                "impure init must keep let for {src}: {:?}",
                body.stmts
            );
        }
    }

    #[test]
    fn eliminates_overwritten_pure_stores_and_folds_let_assign() {
        let dropped = lower("x = 1; x = 2; return x;", &[("x", IrType::I32)]);
        assert_eq!(
            dropped.stmts.len(),
            2,
            "dead assign not dropped: {:?}",
            dropped.stmts
        );
        let Some(TypedStmt::Assign { slot: 0, val }) = dropped.stmts.first() else {
            panic!("expected surviving assign: {:?}", dropped.stmts);
        };
        assert!(matches!(&val.kind, ExprKind::Int(2)));

        let folded = lower("let x = 1; x = y + 1; return x;", &[("y", IrType::I32)]);
        assert_eq!(
            folded.stmts.len(),
            2,
            "let+assign not folded: {:?}",
            folded.stmts
        );
        let Some(TypedStmt::Let { slot: 1, init, .. }) = folded.stmts.first() else {
            panic!("expected folded let: {:?}", folded.stmts);
        };
        assert!(
            matches!(
                &init.kind,
                ExprKind::Bin { op: BinOp::Add, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Local(0))
                        && matches!(&rhs.kind, ExprKind::Int(1))
            ),
            "folded let must hold assigned value: {init:?}"
        );
        assert!(matches!(
            folded.stmts.get(1),
            Some(TypedStmt::Return(Some(e))) if matches!(&e.kind, ExprKind::Local(1))
        ));

        let folded_const = lower("let x = 1; x = 2; return x;", &[]);
        let Some(TypedStmt::Return(Some(ret))) = folded_const.stmts.first() else {
            panic!("expected constant return: {:?}", folded_const.stmts);
        };
        assert!(matches!(&ret.kind, ExprKind::Int(2)));

        let self_read = lower("x = 1; x = x + 1; return x;", &[("x", IrType::I32)]);
        assert_eq!(
            self_read.stmts.len(),
            3,
            "self-reading overwrite must keep both stores: {:?}",
            self_read.stmts
        );
        let Some(TypedStmt::Assign { slot: 0, val }) = self_read.stmts.first() else {
            panic!("expected first assign: {:?}", self_read.stmts);
        };
        assert!(matches!(&val.kind, ExprKind::Int(1)));

        let impure_assign = lower(
            "x = Math.imul(n, 1); x = 2; return x;",
            &[("x", IrType::I32), ("n", IrType::I32)],
        );
        assert_eq!(
            impure_assign.stmts.len(),
            3,
            "impure assigned call must be kept: {:?}",
            impure_assign.stmts
        );
        let Some(TypedStmt::Assign { slot: 0, val }) = impure_assign.stmts.first() else {
            panic!("expected impure assign: {:?}", impure_assign.stmts);
        };
        assert!(matches!(&val.kind, ExprKind::CallIntrinsic { .. }));

        let impure_let = lower(
            "let x = Math.imul(n, 1); x = 2; return x;",
            &[("n", IrType::I32)],
        );
        assert_eq!(
            impure_let.stmts.len(),
            3,
            "impure Let init must be kept: {:?}",
            impure_let.stmts
        );
        let Some(TypedStmt::Let { slot: 1, init, .. }) = impure_let.stmts.first() else {
            panic!("expected impure let: {:?}", impure_let.stmts);
        };
        assert!(matches!(&init.kind, ExprKind::CallIntrinsic { .. }));

        let let_self_read = lower("let x = 1; x = x + 1; return x;", &[]);
        assert_eq!(
            let_self_read.stmts.len(),
            3,
            "let overwrite reading x must keep both: {:?}",
            let_self_read.stmts
        );
        assert!(matches!(
            let_self_read.stmts.first(),
            Some(TypedStmt::Let { slot: 0, .. })
        ));
        assert!(matches!(
            let_self_read.stmts.get(1),
            Some(TypedStmt::Assign { slot: 0, .. })
        ));
    }

    #[test]
    fn reassociates_i32_constants_and_never_f64() {
        for (src, want_op, want_c) in [
            ("return (x + 1) + 2;", BinOp::Add, 3),
            ("return (1 + x) + 2;", BinOp::Add, 3),
            ("return 2 + (x + 1);", BinOp::Add, 3),
            ("return (x - 1) - 2;", BinOp::Sub, 3),
            ("return (x + 5) - 2;", BinOp::Add, 3),
            ("return (x - 1) + 2;", BinOp::Add, 1),
            ("return (x * 3) * 2;", BinOp::Mul, 6),
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(
                    &ret.kind,
                    ExprKind::Bin { op, lhs, rhs }
                        if *op == want_op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(c) if *c == want_c)
                ),
                "expected {want_op:?} by {want_c} for {src}: {ret:?}"
            );
        }
        let shift = lower("return (x * 4) * 2;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = shift.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(
                &ret.kind,
                ExprKind::Bin { op: BinOp::Shl, rhs, .. }
                    if matches!(&rhs.kind, ExprKind::Int(3))
            ),
            "expected shl by 3: {ret:?}"
        );
        for (src, want_op) in [
            ("return (x + 1.0) + 2.0;", BinOp::Add),
            ("return (x * 1.0) * 2.0;", BinOp::Mul),
        ] {
            let body = lower(src, &[("x", IrType::F64)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(
                    &ret.kind,
                    ExprKind::Bin { op, lhs, .. }
                        if *op == want_op && matches!(&lhs.kind, ExprKind::Bin { .. })
                ),
                "F64 must not reassociate {src}: {ret:?}"
            );
        }
    }

    #[test]
    fn inverts_empty_then_i32_if_but_not_f64() {
        for (src, want) in [
            ("if (x < y) {} else { x = 3; } return x;", BinOp::Ge),
            (
                "if (x === y) {} else { x = 3; } return x;",
                BinOp::StrictNotEq,
            ),
            ("if (x !== y) {} else { x = 3; } return x;", BinOp::StrictEq),
        ] {
            let body = lower(src, &[("x", IrType::I32), ("y", IrType::I32)]);
            let Some(TypedStmt::If {
                cond,
                then_body,
                else_body,
            }) = body.stmts.first()
            else {
                panic!("expected if for {src}");
            };
            assert!(
                matches!(&cond.kind, ExprKind::Bin { op, .. } if *op == want),
                "expected {want:?} for {src}: {cond:?}"
            );
            assert_eq!(then_body.len(), 1, "else body must move to then: {src}");
            assert!(else_body.is_empty(), "empty then becomes empty else: {src}");
        }
        let bool_cmp = lower(
            "if (b === c) {} else { b = true; } return b;",
            &[("b", IrType::Bool), ("c", IrType::Bool)],
        );
        let Some(TypedStmt::If {
            cond,
            then_body,
            else_body,
        }) = bool_cmp.stmts.first()
        else {
            panic!("expected if");
        };
        assert!(matches!(
            &cond.kind,
            ExprKind::Bin {
                op: BinOp::StrictNotEq,
                ..
            }
        ));
        assert_eq!((then_body.len(), else_body.len()), (1, 0));

        let f64_body = lower(
            "if (x < y) {} else { x = 1.0; } return x;",
            &[("x", IrType::F64), ("y", IrType::F64)],
        );
        let Some(TypedStmt::If {
            cond,
            then_body,
            else_body,
        }) = f64_body.stmts.first()
        else {
            panic!("expected if");
        };
        assert!(matches!(&cond.kind, ExprKind::Bin { op: BinOp::Lt, .. }));
        assert!(then_body.is_empty());
        assert_eq!(else_body.len(), 1, "F64 empty-then if must not invert");

        let keep = lower(
            "if (x < y) { x = 1; } return x;",
            &[("x", IrType::I32), ("y", IrType::I32)],
        );
        let Some(TypedStmt::If {
            cond,
            then_body,
            else_body,
        }) = keep.stmts.first()
        else {
            panic!("expected if");
        };
        assert!(matches!(&cond.kind, ExprKind::Bin { op: BinOp::Lt, .. }));
        assert_eq!((then_body.len(), else_body.len()), (1, 0));
    }

    #[test]
    fn swaps_negated_bool_if_and_keeps_f64_and_empty_else() {
        let swapped = lower(
            "if (!b) { n = 1; } else { n = 2; } return n;",
            &[("b", IrType::Bool), ("n", IrType::I32)],
        );
        let Some(TypedStmt::If {
            cond,
            then_body,
            else_body,
        }) = swapped.stmts.first()
        else {
            panic!("expected if: {:?}", swapped.stmts);
        };
        assert!(
            matches!(&cond.kind, ExprKind::Local(0)) && cond.ty == IrType::Bool,
            "expected bare b condition: {cond:?}"
        );
        assert!(
            matches!(
                then_body.first(),
                Some(TypedStmt::Assign { val, .. })
                    if matches!(&val.kind, ExprKind::Int(2))
            ),
            "original else must move to then: {then_body:?}"
        );
        assert!(
            matches!(
                else_body.first(),
                Some(TypedStmt::Assign { val, .. })
                    if matches!(&val.kind, ExprKind::Int(1))
            ),
            "original then must move to else: {else_body:?}"
        );

        let f64_kept = lower(
            "if (!x) { n = 1; } else { n = 2; } return n;",
            &[("x", IrType::F64), ("n", IrType::I32)],
        );
        let Some(TypedStmt::If { cond, .. }) = f64_kept.stmts.first() else {
            panic!("expected if: {:?}", f64_kept.stmts);
        };
        assert!(
            matches!(&cond.kind, ExprKind::Un { op: UnOp::Not, .. }),
            "f64 negated cond must stay for NaN semantics: {cond:?}"
        );

        let empty_else = lower(
            "if (!b) { n = 1; } return n;",
            &[("b", IrType::Bool), ("n", IrType::I32)],
        );
        let Some(TypedStmt::If {
            cond,
            then_body,
            else_body,
        }) = empty_else.stmts.first()
        else {
            panic!("expected if: {:?}", empty_else.stmts);
        };
        assert!(
            matches!(&cond.kind, ExprKind::Un { op: UnOp::Not, .. }),
            "empty else must not swap the condition: {cond:?}"
        );
        assert_eq!(then_body.len(), 1);
        assert!(else_body.is_empty());
    }

    #[test]
    fn drops_dead_false_while_loops_but_keeps_impure_conditions() {
        let plain = lower("while (false) { x = 1; } return x;", &[("x", IrType::I32)]);
        assert!(
            !plain
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::While { .. })),
            "while (false) must be dropped: {:?}",
            plain.stmts
        );
        assert_eq!(plain.stmts.len(), 1);
        assert!(matches!(
            &plain.stmts[0],
            TypedStmt::Return(Some(e)) if matches!(&e.kind, ExprKind::Local(0))
        ));

        let folded = lower(
            "while (b && false) { b = true; } return b;",
            &[("b", IrType::Bool)],
        );
        assert!(
            !folded
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::While { .. })),
            "b && false must fold to false and drop the loop: {:?}",
            folded.stmts
        );

        let short = lower(
            "while (false && Math.imul(n, 1)) { n = 1; } return n;",
            &[("n", IrType::I32)],
        );
        assert!(
            !short
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::While { .. })),
            "false && impure must short-circuit to false: {:?}",
            short.stmts
        );
        assert!(
            !format!("{:?}", short.stmts).contains("CallIntrinsic"),
            "impure rhs must not be evaluated: {:?}",
            short.stmts
        );

        let impure = lower(
            "while (Math.imul(n, 1) && false) { n = 1; } return n;",
            &[("n", IrType::I32)],
        );
        let Some(TypedStmt::While { cond, .. }) = impure.stmts.first() else {
            panic!("impure x && false must keep the loop: {:?}", impure.stmts);
        };
        assert!(
            matches!(
                &cond.kind,
                ExprKind::Bin {
                    op: BinOp::BitAnd,
                    ..
                }
            ),
            "impure lhs must not fold x && false: {cond:?}"
        );
    }

    #[test]
    fn simplifies_identical_if_branches_and_keeps_impure_conditions() {
        let pure = lower(
            "if (b) { n = 1; } else { n = 1; } return n;",
            &[("b", IrType::Bool), ("n", IrType::I32)],
        );
        assert!(
            !pure.stmts.iter().any(|s| matches!(s, TypedStmt::If { .. })),
            "identical branches with pure cond must collapse: {:?}",
            pure.stmts
        );
        assert!(matches!(
            pure.stmts.first(),
            Some(TypedStmt::Assign { slot: 1, .. })
        ));
        assert!(matches!(
            pure.stmts.get(1),
            Some(TypedStmt::Return(Some(e))) if matches!(&e.kind, ExprKind::Local(1))
        ));

        let empty = lower("if (b) {} return b;", &[("b", IrType::Bool)]);
        assert!(
            !empty
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::If { .. })),
            "empty pure if must be dropped: {:?}",
            empty.stmts
        );
        assert_eq!(empty.stmts.len(), 1);

        let impure_empty = lower(
            "if (Math.imul(n, 1) === 0) {} return n;",
            &[("n", IrType::I32)],
        );
        assert!(
            !impure_empty
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::If { .. })),
            "empty impure if must become an expression: {:?}",
            impure_empty.stmts
        );
        let Some(TypedStmt::Expr(cond)) = impure_empty.stmts.first() else {
            panic!("expected Expr(cond): {:?}", impure_empty.stmts);
        };
        assert!(matches!(
            &cond.kind,
            ExprKind::Bin {
                op: BinOp::StrictEq,
                ..
            }
        ));
        assert!(matches!(
            impure_empty.stmts.get(1),
            Some(TypedStmt::Return(Some(_)))
        ));

        let impure = lower(
            "if (Math.imul(n, 1) === 0) { n = 1; } else { n = 1; } return n;",
            &[("n", IrType::I32)],
        );
        assert!(
            impure
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::If { .. })),
            "identical branches with impure cond must keep the If: {:?}",
            impure.stmts
        );
    }

    #[test]
    fn folds_boolean_and_or_identities_with_short_circuit_safety() {
        for src in [
            "return b && true;",
            "return b || false;",
            "return true && b;",
            "return false || b;",
        ] {
            let body = lower(src, &[("b", IrType::Bool)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Local(0)) && ret.ty == IrType::Bool,
                "expected bare b for {src}: {ret:?}"
            );
        }

        for (src, want) in [
            ("return b && false;", false),
            ("return b || true;", true),
            ("return false && b;", false),
            ("return true || b;", true),
        ] {
            let body = lower(src, &[("b", IrType::Bool)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Bool(v) if *v == want),
                "expected Bool({want}) for {src}: {ret:?}"
            );
        }

        let dropped_and = lower(
            "return false && Math.imul(n, 1) === 0;",
            &[("n", IrType::I32)],
        );
        let Some(TypedStmt::Return(Some(ret))) = dropped_and.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Bool(false)));
        assert!(
            !format!("{:?}", dropped_and.stmts).contains("CallIntrinsic"),
            "false && impure must not evaluate impure: {:?}",
            dropped_and.stmts
        );

        let kept_and = lower(
            "return true && Math.imul(n, 1) === 0;",
            &[("n", IrType::I32)],
        );
        let Some(TypedStmt::Return(Some(ret))) = kept_and.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(
            &ret.kind,
            ExprKind::Bin {
                op: BinOp::StrictEq,
                ..
            }
        ));

        let dropped_or = lower(
            "return true || Math.imul(n, 1) === 0;",
            &[("n", IrType::I32)],
        );
        let Some(TypedStmt::Return(Some(ret))) = dropped_or.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(&ret.kind, ExprKind::Bool(true)));
        assert!(
            !format!("{:?}", dropped_or.stmts).contains("CallIntrinsic"),
            "true || impure must not evaluate impure: {:?}",
            dropped_or.stmts
        );

        let kept_or = lower(
            "return false || Math.imul(n, 1) === 0;",
            &[("n", IrType::I32)],
        );
        let Some(TypedStmt::Return(Some(ret))) = kept_or.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(
            &ret.kind,
            ExprKind::Bin {
                op: BinOp::StrictEq,
                ..
            }
        ));

        let impure_and = lower(
            "return Math.imul(n, 1) === 0 && false;",
            &[("n", IrType::I32)],
        );
        let Some(TypedStmt::Return(Some(ret))) = impure_and.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(
                &ret.kind,
                ExprKind::Bin {
                    op: BinOp::BitAnd,
                    ..
                }
            ),
            "impure x && false must not fold: {ret:?}"
        );

        let impure_or = lower(
            "return Math.imul(n, 1) === 0 || true;",
            &[("n", IrType::I32)],
        );
        let Some(TypedStmt::Return(Some(ret))) = impure_or.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(
                &ret.kind,
                ExprKind::Bin {
                    op: BinOp::BitOr,
                    ..
                }
            ),
            "impure x || true must not fold: {ret:?}"
        );

        for src in ["return n && true;", "return n || false;"] {
            let body = lower(src, &[("n", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Bin { .. }),
                "non-Bool lhs must not fold {src}: {ret:?}"
            );
        }
    }

    #[test]
    fn folds_bool_equality_with_boolean_literals() {
        for (src, want_not) in [
            ("return b === true;", false),
            ("return true === b;", false),
            ("return b === false;", true),
            ("return false === b;", true),
        ] {
            let body = lower(src, &[("b", IrType::Bool)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            if want_not {
                assert!(
                    matches!(
                        &ret.kind,
                        ExprKind::Un { op: UnOp::Not, val }
                            if matches!(&val.kind, ExprKind::Local(0))
                    ),
                    "expected !b for {src}: {ret:?}"
                );
            } else {
                assert!(
                    matches!(&ret.kind, ExprKind::Local(0)),
                    "expected b for {src}: {ret:?}"
                );
            }
        }

        let cmp = lower("return (n < 1) === false;", &[("n", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = cmp.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&ret.kind, ExprKind::Bin { op: BinOp::Ge, .. }),
            "expected inverted compare: {ret:?}"
        );

        let non_bool = lower("return n === true;", &[("n", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = non_bool.stmts.first() else {
            panic!("expected return");
        };
        assert!(matches!(
            &ret.kind,
            ExprKind::Bin {
                op: BinOp::StrictEq,
                ..
            }
        ));

        let local_bool = TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Local(0),
        };
        let eq = fold_bin(BinOp::Eq, local_bool.clone(), bool_expr(true), IrType::Bool);
        assert!(matches!(&eq.kind, ExprKind::Local(0)));
        let neq = fold_bin(BinOp::Eq, local_bool, bool_expr(false), IrType::Bool);
        assert!(matches!(&neq.kind, ExprKind::Un { op: UnOp::Not, .. }));
    }

    #[test]
    fn folds_i32_shift_masks_mul_neg_and_double_unary() {
        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        for (op, shift, want) in [
            (BinOp::Shl, 33, 1),
            (BinOp::Shl, -1, 31),
            (BinOp::Shl, 32, 0),
            (BinOp::Shr, 33, 1),
            (BinOp::Shr, 64, 0),
            (BinOp::Ushr, 34, 2),
            (BinOp::Ushr, 32, 0),
        ] {
            let folded = fold_bin(op, x.clone(), int_expr(shift), IrType::I32);
            let ok = if want == 0 {
                matches!(&folded.kind, ExprKind::Local(0))
            } else {
                matches!(
                    &folded.kind,
                    ExprKind::Bin { op: got, lhs, rhs }
                        if *got == op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(k) if *k == want)
                )
            };
            assert!(ok, "{op:?} by {shift} must mask to {want}: {folded:?}");
        }

        let f64_x = TypedExpr {
            ty: IrType::F64,
            kind: ExprKind::Local(0),
        };
        let kept_f64 = fold_bin(BinOp::Shl, f64_x, int_expr(33), IrType::F64);
        assert!(matches!(
            &kept_f64.kind,
            ExprKind::Bin { op: BinOp::Shl, rhs, .. }
                if matches!(&rhs.kind, ExprKind::Int(33))
        ));
        let bool_rhs = TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Bool(false),
        };
        let kept_bool = fold_bin(BinOp::Shl, x.clone(), bool_rhs, IrType::I32);
        assert!(matches!(
            &kept_bool.kind,
            ExprKind::Bin { op: BinOp::Shl, rhs, .. }
                if matches!(&rhs.kind, ExprKind::Bool(false))
        ));
        let local_rhs = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(1),
        };
        let kept_local = fold_bin(BinOp::Shr, x.clone(), local_rhs, IrType::I32);
        assert!(matches!(
            &kept_local.kind,
            ExprKind::Bin { op: BinOp::Shr, rhs, .. }
                if matches!(&rhs.kind, ExprKind::Local(1))
        ));

        for folded in [
            fold_bin(BinOp::Mul, x.clone(), int_expr(-1), IrType::I32),
            fold_bin(BinOp::Mul, int_expr(-1), x.clone(), IrType::I32),
        ] {
            assert!(
                matches!(
                    &folded.kind,
                    ExprKind::Un { op: UnOp::Neg, val }
                        if matches!(&val.kind, ExprKind::Local(0))
                ),
                "x * -1 must fold to neg: {folded:?}"
            );
        }
        for (src, ty) in [
            ("return x * -1;", IrType::I32),
            ("return -1 * x;", IrType::I32),
        ] {
            let body = lower(src, &[("x", ty)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(
                    &ret.kind,
                    ExprKind::Un { op: UnOp::Neg, val }
                        if matches!(&val.kind, ExprKind::Local(0))
                ),
                "expected neg for {src}: {ret:?}"
            );
        }
        let mul_f64 = lower("return x * -1;", &[("x", IrType::F64)]);
        let Some(TypedStmt::Return(Some(ret))) = mul_f64.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&ret.kind, ExprKind::Bin { op: BinOp::Mul, .. }),
            "F64 mul -1 must stay mul: {ret:?}"
        );

        for (src, ty) in [
            ("return -(-x);", IrType::I32),
            ("return -(-x);", IrType::F64),
        ] {
            let body = lower(src, &[("x", ty.clone())]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Local(0)) && ret.ty == ty,
                "double neg must fold to x for {ty:?}: {ret:?}"
            );
        }
        let bool_neg = TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Un {
                op: UnOp::Neg,
                val: Box::new(TypedExpr {
                    ty: IrType::Bool,
                    kind: ExprKind::Local(0),
                }),
            },
        };
        let kept_neg = fold_un(UnOp::Neg, bool_neg, IrType::Bool);
        assert!(matches!(&kept_neg.kind, ExprKind::Un { op: UnOp::Neg, .. }));

        let bitnot = |e: TypedExpr| TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Un {
                op: UnOp::BitNot,
                val: Box::new(e),
            },
        };
        let double_bitnot = fold_un(UnOp::BitNot, bitnot(x), IrType::I32);
        assert!(
            matches!(&double_bitnot.kind, ExprKind::Local(0)) && double_bitnot.ty == IrType::I32,
            "double bitnot must fold to x: {double_bitnot:?}"
        );
        let f64_rhs = TypedExpr {
            ty: IrType::F64,
            kind: ExprKind::Local(0),
        };
        let kept_bitnot = fold_un(UnOp::BitNot, bitnot(f64_rhs), IrType::I32);
        assert!(
            matches!(
                &kept_bitnot.kind,
                ExprKind::Un {
                    op: UnOp::BitNot,
                    val
                } if matches!(&val.kind, ExprKind::Un { op: UnOp::BitNot, .. })
            ),
            "F64 double bitnot must stay unfolded: {kept_bitnot:?}"
        );
    }

    #[test]
    fn folds_i32_negated_arith_and_keeps_impure_add_order() {
        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        let y = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(1),
        };
        let double = fold_un(UnOp::Neg, neg_i32(x.clone()), IrType::I32);
        assert!(
            matches!(&double.kind, ExprKind::Local(0)) && double.ty == IrType::I32,
            "double i32 neg must fold to x: {double:?}"
        );
        let add_neg_rhs = fold_bin(BinOp::Add, x.clone(), neg_i32(y.clone()), IrType::I32);
        assert!(
            matches!(
                &add_neg_rhs.kind,
                ExprKind::Bin { op: BinOp::Sub, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Local(0))
                        && matches!(&rhs.kind, ExprKind::Local(1))
            ),
            "x + (-y) must fold to x - y: {add_neg_rhs:?}"
        );
        let sub_neg_rhs = fold_bin(BinOp::Sub, x.clone(), neg_i32(y.clone()), IrType::I32);
        assert!(
            matches!(
                &sub_neg_rhs.kind,
                ExprKind::Bin { op: BinOp::Add, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Local(0))
                        && matches!(&rhs.kind, ExprKind::Local(1))
            ),
            "x - (-y) must fold to x + y: {sub_neg_rhs:?}"
        );
        let neg_lhs_add = fold_bin(BinOp::Add, neg_i32(x.clone()), y.clone(), IrType::I32);
        assert!(
            matches!(
                &neg_lhs_add.kind,
                ExprKind::Bin { op: BinOp::Sub, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Local(1))
                        && matches!(&rhs.kind, ExprKind::Local(0))
            ),
            "pure (-x) + y must fold to y - x: {neg_lhs_add:?}"
        );
        let f64_add = fold_bin(
            BinOp::Add,
            TypedExpr {
                ty: IrType::F64,
                kind: ExprKind::Local(0),
            },
            TypedExpr {
                ty: IrType::F64,
                kind: ExprKind::Un {
                    op: UnOp::Neg,
                    val: Box::new(TypedExpr {
                        ty: IrType::F64,
                        kind: ExprKind::Local(1),
                    }),
                },
            },
            IrType::F64,
        );
        assert!(
            matches!(&f64_add.kind, ExprKind::Bin { op: BinOp::Add, .. }),
            "F64 x + (-y) must stay add: {f64_add:?}"
        );

        let call_a = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::CallDirect {
                callee: FnId(0),
                args: Vec::new(),
            },
        };
        let call_b = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::CallDirect {
                callee: FnId(1),
                args: Vec::new(),
            },
        };
        let kept = fold_bin(
            BinOp::Add,
            neg_i32(call_a.clone()),
            call_b.clone(),
            IrType::I32,
        );
        assert!(
            matches!(
                &kept.kind,
                ExprKind::Bin { op: BinOp::Add, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Un { op: UnOp::Neg, .. })
                        && matches!(&rhs.kind, ExprKind::CallDirect { .. })
            ),
            "impure (-call1()) + call2() must not reorder: {kept:?}"
        );
        let kept_pure_lhs = fold_bin(BinOp::Add, neg_i32(x.clone()), call_b.clone(), IrType::I32);
        assert!(
            matches!(&kept_pure_lhs.kind, ExprKind::Bin { op: BinOp::Add, .. }),
            "impure rhs must block (-x) + call() reorder: {kept_pure_lhs:?}"
        );
        let kept_pure_rhs = fold_bin(BinOp::Add, neg_i32(call_a.clone()), y.clone(), IrType::I32);
        assert!(
            matches!(&kept_pure_rhs.kind, ExprKind::Bin { op: BinOp::Add, .. }),
            "impure lhs must block (-call()) + y reorder: {kept_pure_rhs:?}"
        );
        let sub_impure = fold_bin(BinOp::Add, x, neg_i32(call_a.clone()), IrType::I32);
        assert!(
            matches!(&sub_impure.kind, ExprKind::Bin { op: BinOp::Sub, .. }),
            "x + (-call()) keeps order and folds: {sub_impure:?}"
        );
        let neg_sub_impure = fold_bin(BinOp::Sub, y, neg_i32(call_b), IrType::I32);
        assert!(
            matches!(&neg_sub_impure.kind, ExprKind::Bin { op: BinOp::Add, .. }),
            "x - (-call()) keeps order and folds: {neg_sub_impure:?}"
        );
    }

    #[test]
    fn folds_i32_negated_equality_and_keeps_order_comparisons() {
        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        let y = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(1),
        };
        for op in [BinOp::Eq, BinOp::StrictEq, BinOp::NotEq, BinOp::StrictNotEq] {
            let folded = fold_bin(op, neg_i32(x.clone()), neg_i32(y.clone()), IrType::Bool);
            assert!(
                matches!(
                    &folded.kind,
                    ExprKind::Bin { op: got, lhs, rhs }
                        if *got == op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Local(1))
                ),
                "(-x) {op:?} (-y) must drop both negations: {folded:?}"
            );
        }
        for (op, constant, expected) in [
            (BinOp::Eq, 5, -5),
            (BinOp::StrictEq, 5, -5),
            (BinOp::NotEq, 5, -5),
            (BinOp::StrictNotEq, 5, -5),
            (BinOp::Eq, i32::MIN, i32::MIN),
            (BinOp::NotEq, i32::MIN, i32::MIN),
        ] {
            let folded = fold_bin(op, neg_i32(x.clone()), int_expr(constant), IrType::Bool);
            assert!(
                matches!(
                    &folded.kind,
                    ExprKind::Bin { op: got, lhs, rhs }
                        if *got == op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(k) if *k == expected)
                ),
                "(-x) {op:?} {constant} must fold to x {op:?} {expected}: {folded:?}"
            );
            let symmetric = fold_bin(op, int_expr(constant), neg_i32(x.clone()), IrType::Bool);
            assert!(
                matches!(
                    &symmetric.kind,
                    ExprKind::Bin { op: got, lhs, rhs }
                        if *got == op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(k) if *k == expected)
                ),
                "{constant} {op:?} (-x) must fold symmetrically: {symmetric:?}"
            );
        }
        for op in [BinOp::Lt, BinOp::Le, BinOp::Gt, BinOp::Ge] {
            let folded = fold_bin(op, neg_i32(x.clone()), neg_i32(y.clone()), IrType::Bool);
            assert!(
                matches!(
                    &folded.kind,
                    ExprKind::Bin { op: got, lhs, rhs }
                        if *got == op
                            && matches!(&lhs.kind, ExprKind::Un { op: UnOp::Neg, .. })
                            && matches!(&rhs.kind, ExprKind::Un { op: UnOp::Neg, .. })
                ),
                "(-x) {op:?} (-y) must not fold (i32::MIN wraps): {folded:?}"
            );
        }
    }

    #[test]
    fn lifts_else_after_always_returning_then_branch() {
        let body = lower(
            "if (b) { return 1; } else { return 2; }",
            &[("b", IrType::Bool)],
        );
        assert_eq!(body.stmts.len(), 2, "else must lift: {:?}", body.stmts);
        let Some(TypedStmt::If {
            then_body,
            else_body,
            ..
        }) = body.stmts.first()
        else {
            panic!("expected if: {:?}", body.stmts);
        };
        assert!(
            else_body.is_empty()
                && then_body.len() == 1
                && matches!(then_body.first(), Some(TypedStmt::Return(Some(_)))),
            "then branch must return and else must be empty: {:?}",
            body.stmts
        );
        assert!(
            matches!(
                body.stmts.get(1),
                Some(TypedStmt::Return(Some(e))) if matches!(&e.kind, ExprKind::Int(2))
            ),
            "lifted else return must follow the if: {:?}",
            body.stmts
        );

        let kept = lower(
            "if (b) { n = 1; } else { return 2; }",
            &[("b", IrType::Bool), ("n", IrType::I32)],
        );
        let Some(TypedStmt::If {
            then_body,
            else_body,
            ..
        }) = kept.stmts.first()
        else {
            panic!("expected if: {:?}", kept.stmts);
        };
        assert!(
            matches!(then_body.first(), Some(TypedStmt::Assign { .. }))
                && else_body.len() == 1
                && matches!(else_body.first(), Some(TypedStmt::Return(Some(_)))),
            "non-returning then must keep else inline: {:?}",
            kept.stmts
        );

        let cond = TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Local(0),
        };
        let both = vec![TypedStmt::If {
            cond: cond.clone(),
            then_body: vec![TypedStmt::Return(None)],
            else_body: vec![TypedStmt::Return(None)],
        }];
        assert!(
            always_returns(&both),
            "both branches returning must terminate"
        );
        let open = vec![TypedStmt::If {
            cond,
            then_body: vec![TypedStmt::Return(None)],
            else_body: Vec::new(),
        }];
        assert!(!always_returns(&open), "if without else must fall through");
    }

    #[test]
    fn propagates_unmutated_consts_and_copies_into_while_and_if() {
        let while_const = lower(
            "let limit = 10; let i = 0; while (i < limit) { i = i + 1; \
             if (i === limit) { return limit; } } return i;",
            &[],
        );
        assert!(
            !format!("{:?}", while_const.stmts).contains("Local(0)"),
            "unmutated limit must not be read: {:?}",
            while_const.stmts
        );
        let Some(TypedStmt::While { cond, body }) = while_const
            .stmts
            .iter()
            .find(|s| matches!(s, TypedStmt::While { .. }))
        else {
            panic!("expected while: {:?}", while_const.stmts);
        };
        assert!(
            matches!(&cond.kind, ExprKind::Bin { op: BinOp::Lt, rhs, .. }
                if matches!(&rhs.kind, ExprKind::Int(10))),
            "expected i < 10 condition: {cond:?}"
        );
        let Some(TypedStmt::If {
            cond, then_body, ..
        }) = body.iter().find(|s| matches!(s, TypedStmt::If { .. }))
        else {
            panic!("expected if in loop body: {body:?}");
        };
        assert!(
            matches!(&cond.kind, ExprKind::Bin { op: BinOp::StrictEq, rhs, .. }
                if matches!(&rhs.kind, ExprKind::Int(10))),
            "expected i === 10 condition: {cond:?}"
        );
        assert!(
            matches!(
                then_body.first(),
                Some(TypedStmt::Return(Some(e))) if matches!(&e.kind, ExprKind::Int(10))
            ),
            "expected return 10: {then_body:?}"
        );

        let if_const = lower(
            "let step = 7; let n = 0; if (n < step) { n = step; } else { return step; } return n;",
            &[],
        );
        assert!(
            !format!("{:?}", if_const.stmts).contains("Local(0)"),
            "unmutated step must not be read: {:?}",
            if_const.stmts
        );
        let Some(TypedStmt::If {
            cond,
            then_body,
            else_body,
        }) = if_const.stmts.get(1)
        else {
            panic!("expected if after let: {:?}", if_const.stmts);
        };
        assert!(
            matches!(&cond.kind, ExprKind::Bin { op: BinOp::Lt, rhs, .. }
                if matches!(&rhs.kind, ExprKind::Int(7))),
            "expected n < 7 condition: {cond:?}"
        );
        assert!(
            matches!(
                then_body.first(),
                Some(TypedStmt::Assign { val, .. }) if matches!(&val.kind, ExprKind::Int(7))
            ),
            "expected n = 7 branch: {then_body:?}"
        );
        assert!(
            matches!(
                else_body.first(),
                Some(TypedStmt::Return(Some(e))) if matches!(&e.kind, ExprKind::Int(7))
            ),
            "expected return 7 else branch: {else_body:?}"
        );

        let while_copy = lower(
            "let limit = x; let i = 0; while (i < limit) { i = i + 1; } return i;",
            &[("x", IrType::I32)],
        );
        assert!(
            !format!("{:?}", while_copy.stmts).contains("Local(1)"),
            "limit copy let and reads must be dropped: {:?}",
            while_copy.stmts
        );
        let Some(TypedStmt::While { cond, .. }) = while_copy
            .stmts
            .iter()
            .find(|s| matches!(s, TypedStmt::While { .. }))
        else {
            panic!("expected while: {:?}", while_copy.stmts);
        };
        assert!(
            matches!(&cond.kind, ExprKind::Bin { op: BinOp::Lt, lhs, rhs }
                if matches!(&lhs.kind, ExprKind::Local(2))
                    && matches!(&rhs.kind, ExprKind::Local(0))),
            "expected i < x condition: {cond:?}"
        );

        let if_copy = lower(
            "let a = x; let n = 0; if (n < a) { n = a; } return n;",
            &[("x", IrType::I32)],
        );
        assert!(
            !format!("{:?}", if_copy.stmts).contains("Local(1)"),
            "a copy let and reads must be dropped: {:?}",
            if_copy.stmts
        );
        let Some(TypedStmt::If {
            cond, then_body, ..
        }) = if_copy.stmts.get(1)
        else {
            panic!("expected if: {:?}", if_copy.stmts);
        };
        assert!(
            matches!(&cond.kind, ExprKind::Bin { op: BinOp::Lt, rhs, .. }
                if matches!(&rhs.kind, ExprKind::Local(0))),
            "expected n < x condition: {cond:?}"
        );
        assert!(
            matches!(
                then_body.first(),
                Some(TypedStmt::Assign { val, .. }) if matches!(&val.kind, ExprKind::Local(0))
            ),
            "expected n = x branch: {then_body:?}"
        );
    }

    #[test]
    fn blocks_const_and_copy_propagation_when_mutated_in_while_or_if() {
        let mutated_loop = lower(
            "let limit = 10; let i = 0; while (i < limit) { limit = 12; i = i + 1; } return limit;",
            &[],
        );
        assert!(
            mutated_loop
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { slot: 0, .. })),
            "loop-mutated limit must keep its Let: {:?}",
            mutated_loop.stmts
        );
        let Some(TypedStmt::While { cond, .. }) = mutated_loop
            .stmts
            .iter()
            .find(|s| matches!(s, TypedStmt::While { .. }))
        else {
            panic!("expected while: {:?}", mutated_loop.stmts);
        };
        assert!(
            matches!(&cond.kind, ExprKind::Bin { rhs, .. }
                if matches!(&rhs.kind, ExprKind::Local(0))),
            "loop-mutated limit must stay a Local: {cond:?}"
        );

        let mutated_if = lower(
            "let k = 10; let r = 0; if (x === 1) { k = 20; r = k; } return r;",
            &[("x", IrType::I32)],
        );
        assert!(
            mutated_if
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { slot: 1, .. })),
            "if-mutated k must keep its Let: {:?}",
            mutated_if.stmts
        );
        let Some(TypedStmt::If { then_body, .. }) = mutated_if
            .stmts
            .iter()
            .find(|s| matches!(s, TypedStmt::If { .. }))
        else {
            panic!("expected if: {:?}", mutated_if.stmts);
        };
        assert!(
            then_body
                .iter()
                .any(|s| matches!(s, TypedStmt::Assign { val, .. }
                if matches!(&val.kind, ExprKind::Local(1)))),
            "if-mutated k read must stay a Local: {then_body:?}"
        );

        let mutated_copy = lower(
            "let y = x; let i = 0; while (i < 4) { x = i; i = i + 1; } return y;",
            &[("x", IrType::I32)],
        );
        assert!(
            mutated_copy
                .stmts
                .iter()
                .any(|s| matches!(s, TypedStmt::Let { slot: 1, .. })),
            "loop-mutated source must keep the copy Let: {:?}",
            mutated_copy.stmts
        );
    }

    #[test]
    fn folds_nested_i32_shifts_only_when_counts_sum_below_32() {
        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        let shift =
            |op: BinOp, base: TypedExpr, k: i32| fold_bin(op, base, int_expr(k), IrType::I32);
        for op in [BinOp::Shl, BinOp::Shr, BinOp::Ushr] {
            let folded = shift(op, shift(op, x.clone(), 2), 3);
            assert!(
                matches!(
                    &folded.kind,
                    ExprKind::Bin { op: got, lhs, rhs }
                        if *got == op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(k) if *k == 5)
                ),
                "{op:?} nested shifts must fold to 5: {folded:?}"
            );
            let boundary = shift(op, shift(op, x.clone(), 30), 1);
            assert!(
                matches!(
                    &boundary.kind,
                    ExprKind::Bin { op: got, rhs, .. }
                        if *got == op && matches!(&rhs.kind, ExprKind::Int(31))
                ),
                "{op:?} sum 31 must still fold: {boundary:?}"
            );
            let overflow = shift(op, shift(op, x.clone(), 20), 20);
            assert!(
                matches!(
                    &overflow.kind,
                    ExprKind::Bin { lhs, rhs, .. }
                        if matches!(&lhs.kind, ExprKind::Bin { .. })
                            && matches!(&rhs.kind, ExprKind::Int(20))
                ),
                "{op:?} sum >= 32 must not fold: {overflow:?}"
            );
        }
        for (inner_op, outer_op) in [
            (BinOp::Shl, BinOp::Shr),
            (BinOp::Shr, BinOp::Ushr),
            (BinOp::Ushr, BinOp::Shl),
        ] {
            let kept = shift(outer_op, shift(inner_op, x.clone(), 3), 2);
            assert!(
                matches!(
                    &kept.kind,
                    ExprKind::Bin { op, lhs, rhs }
                        if *op == outer_op
                            && matches!(&lhs.kind, ExprKind::Bin { op: inner, .. }
                                if *inner == inner_op)
                            && matches!(&rhs.kind, ExprKind::Int(2))
                ),
                "mixed {inner_op:?}/{outer_op:?} must not fold: {kept:?}"
            );
        }
    }

    #[test]
    fn folds_i32_bitwise_chains_absorption_and_demorgan() {
        for (src, want_op, want_const) in [
            ("return (x & 7) & 7;", BinOp::BitAnd, Some(7)),
            ("return (x | 7) | 7;", BinOp::BitOr, Some(7)),
            ("return (x & y) & x;", BinOp::BitAnd, None),
            ("return (x | y) | x;", BinOp::BitOr, None),
            ("return (x & y) & y;", BinOp::BitAnd, None),
            ("return (x | y) | y;", BinOp::BitOr, None),
        ] {
            let body = lower(src, &[("x", IrType::I32), ("y", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}: {:?}", body.stmts);
            };
            let ok = match (want_op, want_const) {
                (BinOp::BitAnd, Some(c)) => matches!(
                    &ret.kind,
                    ExprKind::Bin { op: BinOp::BitAnd, lhs, rhs }
                        if matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(k) if *k == c)
                ),
                (BinOp::BitOr, Some(c)) => matches!(
                    &ret.kind,
                    ExprKind::Bin { op: BinOp::BitOr, lhs, rhs }
                        if matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(k) if *k == c)
                ),
                _ => matches!(
                    &ret.kind,
                    ExprKind::Bin { op, lhs, rhs }
                        if *op == want_op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Local(1))
                ),
            };
            assert!(ok, "duplicate mask/absorb must fold {src}: {ret:?}");
        }
        for (src, want_slot) in [
            ("return (x ^ 7) ^ 7;", 0u32),
            ("return (x ^ y) ^ y;", 0),
            ("return (x ^ y) ^ x;", 1),
            ("return (x & y) | x;", 0),
            ("return (x | y) & y;", 1),
        ] {
            let body = lower(src, &[("x", IrType::I32), ("y", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}: {:?}", body.stmts);
            };
            assert!(
                matches!(&ret.kind, ExprKind::Local(slot) if *slot == want_slot),
                "expected local {want_slot} for {src}: {ret:?}"
            );
        }

        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        let y = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(1),
        };
        let impure = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::CallIntrinsic {
                name: "Math.imul".to_owned(),
                args: vec![
                    TypedExpr {
                        ty: IrType::I32,
                        kind: ExprKind::Local(0),
                    },
                    int_expr(1),
                ],
            },
        };
        let impure_and = fold_bin(
            BinOp::BitAnd,
            fold_bin(BinOp::BitAnd, impure.clone(), y.clone(), IrType::I32),
            impure.clone(),
            IrType::I32,
        );
        assert!(
            matches!(&impure_and.kind, ExprKind::Bin { lhs, .. }
                if matches!(&lhs.kind, ExprKind::Bin { .. })),
            "impure duplicate mask must stay nested: {impure_and:?}"
        );
        let impure_b = fold_bin(
            BinOp::BitAnd,
            fold_bin(BinOp::BitAnd, x.clone(), impure.clone(), IrType::I32),
            impure.clone(),
            IrType::I32,
        );
        assert!(
            matches!(&impure_b.kind, ExprKind::Bin { lhs, .. }
                if matches!(&lhs.kind, ExprKind::Bin { .. })),
            "impure duplicated rhs mask must stay nested: {impure_b:?}"
        );
        let impure_absorb_a = fold_bin(
            BinOp::BitOr,
            fold_bin(BinOp::BitAnd, impure.clone(), y.clone(), IrType::I32),
            impure.clone(),
            IrType::I32,
        );
        assert!(
            matches!(&impure_absorb_a.kind, ExprKind::Bin { lhs, .. }
                if matches!(&lhs.kind, ExprKind::Bin { .. })),
            "impure absorption lhs must stay nested: {impure_absorb_a:?}"
        );
        let impure_absorb_b = fold_bin(
            BinOp::BitOr,
            fold_bin(BinOp::BitAnd, x.clone(), impure.clone(), IrType::I32),
            x.clone(),
            IrType::I32,
        );
        assert!(
            matches!(&impure_absorb_b.kind, ExprKind::Bin { lhs, .. }
                if matches!(&lhs.kind, ExprKind::Bin { .. })),
            "impure absorption rhs must stay nested: {impure_absorb_b:?}"
        );
        let impure_xor = fold_bin(
            BinOp::BitXor,
            fold_bin(BinOp::BitXor, x.clone(), impure.clone(), IrType::I32),
            impure.clone(),
            IrType::I32,
        );
        assert!(
            matches!(&impure_xor.kind, ExprKind::Bin { lhs, .. }
                if matches!(&lhs.kind, ExprKind::Bin { .. })),
            "impure xor cancellation must stay nested: {impure_xor:?}"
        );
        let kept_call = fold_bin(
            BinOp::BitXor,
            fold_bin(BinOp::BitXor, x.clone(), impure.clone(), IrType::I32),
            x.clone(),
            IrType::I32,
        );
        assert!(
            matches!(&kept_call.kind, ExprKind::CallIntrinsic { .. }),
            "pure duplicate xor must keep the impure operand: {kept_call:?}"
        );

        let bitnot = |e: TypedExpr| TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Un {
                op: UnOp::BitNot,
                val: Box::new(e),
            },
        };
        let dm_and = fold_bin(
            BinOp::BitAnd,
            bitnot(x.clone()),
            bitnot(y.clone()),
            IrType::I32,
        );
        assert!(
            matches!(
                &dm_and.kind,
                ExprKind::Un { op: UnOp::BitNot, val }
                    if matches!(
                        &val.kind,
                        ExprKind::Bin { op: BinOp::BitOr, lhs, rhs }
                            if matches!(&lhs.kind, ExprKind::Local(0))
                                && matches!(&rhs.kind, ExprKind::Local(1))
                    )
            ),
            "expected ~(x | y): {dm_and:?}"
        );
        let dm_or = fold_bin(
            BinOp::BitOr,
            bitnot(x.clone()),
            bitnot(y.clone()),
            IrType::I32,
        );
        assert!(
            matches!(
                &dm_or.kind,
                ExprKind::Un { op: UnOp::BitNot, val }
                    if matches!(
                        &val.kind,
                        ExprKind::Bin { op: BinOp::BitAnd, lhs, rhs }
                            if matches!(&lhs.kind, ExprKind::Local(0))
                                && matches!(&rhs.kind, ExprKind::Local(1))
                    )
            ),
            "expected ~(x & y): {dm_or:?}"
        );
        let dm_xor = fold_bin(
            BinOp::BitXor,
            bitnot(x.clone()),
            bitnot(y.clone()),
            IrType::I32,
        );
        assert!(
            matches!(
                &dm_xor.kind,
                ExprKind::Bin { op: BinOp::BitXor, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Local(0))
                        && matches!(&rhs.kind, ExprKind::Local(1))
            ),
            "expected x ^ y: {dm_xor:?}"
        );
        let double = fold_un(UnOp::BitNot, bitnot(x), IrType::I32);
        assert!(
            matches!(&double.kind, ExprKind::Local(0)),
            "double complement must fold to x: {double:?}"
        );
    }

    #[test]
    fn normalizes_i32_equality_chains_and_keeps_orderings() {
        for (src, want_op, want_c) in [
            ("return (x + 5) === 7;", BinOp::StrictEq, 2),
            ("return 7 === (x + 5);", BinOp::StrictEq, 2),
            ("return (x - 3) === 5;", BinOp::StrictEq, 8),
            ("return (x ^ 5) !== 7;", BinOp::StrictNotEq, 2),
            ("return (5 ^ x) === 7;", BinOp::StrictEq, 2),
            (
                "return (x + 2147483647) === -2147483647;",
                BinOp::StrictEq,
                2,
            ),
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}: {:?}", body.stmts);
            };
            assert!(
                matches!(
                    &ret.kind,
                    ExprKind::Bin { op, lhs, rhs }
                        if *op == want_op
                            && matches!(&lhs.kind, ExprKind::Local(0))
                            && matches!(&rhs.kind, ExprKind::Int(c) if *c == want_c)
                ),
                "expected {want_op:?} by {want_c} for {src}: {ret:?}"
            );
        }
        let ordering = lower("return (x + 1) < 3;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = ordering.stmts.first() else {
            panic!("expected return: {:?}", ordering.stmts);
        };
        assert!(
            matches!(
                &ret.kind,
                ExprKind::Bin { op: BinOp::Lt, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Bin { op: BinOp::Add, .. })
                        && matches!(&rhs.kind, ExprKind::Int(3))
            ),
            "signed ordering must not normalize through wrapping: {ret:?}"
        );
        let impure = lower("return (Math.imul(n, 1) + 1) === 3;", &[("n", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = impure.stmts.first() else {
            panic!("expected return: {:?}", impure.stmts);
        };
        assert!(
            matches!(
                &ret.kind,
                ExprKind::Bin { op: BinOp::StrictEq, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::CallIntrinsic { .. })
                        && matches!(&rhs.kind, ExprKind::Int(2))
            ),
            "impure base must remain once: {ret:?}"
        );
    }

    #[test]
    fn folds_nonneg_i32_div_mod_pow2_and_keeps_negative_controls() {
        let masked = lower("return (x & 255) % 16;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = masked.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(
                &ret.kind,
                ExprKind::Bin { op: BinOp::BitAnd, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Bin { op: BinOp::BitAnd, .. })
                        && matches!(&rhs.kind, ExprKind::Int(15))
            ),
            "expected (x & 255) & 15: {ret:?}"
        );

        let x = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Local(0),
        };
        let shifted = fold_bin(BinOp::Ushr, x.clone(), int_expr(1), IrType::I32);
        let div = fold_bin(BinOp::Div, shifted.clone(), int_expr(4), IrType::I32);
        assert!(
            matches!(
                &div.kind,
                ExprKind::Bin { op: BinOp::Ushr, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Bin { op: BinOp::Ushr, .. })
                        && matches!(&rhs.kind, ExprKind::Int(2))
            ),
            "expected (x >>> 1) >>> 2: {div:?}"
        );
        let modded = fold_bin(BinOp::Mod, shifted, int_expr(4), IrType::I32);
        assert!(
            matches!(
                &modded.kind,
                ExprKind::Bin { op: BinOp::BitAnd, lhs, rhs }
                    if matches!(&lhs.kind, ExprKind::Bin { op: BinOp::Ushr, .. })
                        && matches!(&rhs.kind, ExprKind::Int(3))
            ),
            "expected (x >>> 1) & 3: {modded:?}"
        );

        let div_one = fold_bin(BinOp::Div, x.clone(), int_expr(1), IrType::I32);
        assert!(matches!(&div_one.kind, ExprKind::Local(0)));
        let mod_one = fold_bin(BinOp::Mod, x.clone(), int_expr(1), IrType::I32);
        assert!(matches!(&mod_one.kind, ExprKind::Int(0)));

        let float_div = lower("return (x & 255) / 4;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = float_div.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&ret.kind, ExprKind::Bin { op: BinOp::Div, .. }),
            "F64-typed `/` must keep float division: {ret:?}"
        );
        let unmasked = lower("return x % 16;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = unmasked.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&ret.kind, ExprKind::Bin { op: BinOp::Mod, .. }),
            "unmasked x % 16 must keep mod: {ret:?}"
        );
        let neg_mask = fold_bin(
            BinOp::Mod,
            fold_bin(BinOp::BitAnd, x, int_expr(-2), IrType::I32),
            int_expr(16),
            IrType::I32,
        );
        assert!(
            matches!(&neg_mask.kind, ExprKind::Bin { op: BinOp::Mod, .. }),
            "x & -2 has no non-negative proof: {neg_mask:?}"
        );
        let impure = lower("return Math.imul(n, 1) % 1;", &[("n", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = impure.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(
                &ret.kind,
                ExprKind::Bin { op: BinOp::Mod, lhs, .. }
                    if matches!(&lhs.kind, ExprKind::CallIntrinsic { .. })
            ),
            "impure call() % 1 must keep the call: {ret:?}"
        );
    }

    #[test]
    fn folds_zero_and_neg_shift_and_subsumed_mask_identities() {
        for src in ["return 0 << y;", "return 0 >> y;", "return 0 >>> y;"] {
            let body = lower(src, &[("y", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Int(0)),
                "zero shift must fold to 0 for {src}: {ret:?}"
            );
        }
        for src in [
            "return x << 0;",
            "return x >> 0;",
            "return x >>> 0;",
            "return x << 32;",
            "return x >> 64;",
            "return x >>> 32;",
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Local(0)),
                "shift by multiple of 32 must keep x for {src}: {ret:?}"
            );
        }
        let neg_shr = lower("return (-1) >> y;", &[("y", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = neg_shr.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&ret.kind, ExprKind::Int(-1)),
            "(-1) >> y must fold to -1: {ret:?}"
        );
        let neg_ushr = lower("return (-1) >>> y;", &[("y", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = neg_ushr.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(
                &ret.kind,
                ExprKind::Bin { op: BinOp::Ushr, lhs, .. }
                    if matches!(&lhs.kind, ExprKind::Int(-1))
            ),
            "(-1) >>> y must not fold to -1: {ret:?}"
        );
        for src in [
            "return 0 << Math.imul(y, 1);",
            "return 0 >> Math.imul(y, 1);",
            "return 0 >>> Math.imul(y, 1);",
            "return (-1) >> Math.imul(y, 1);",
        ] {
            let body = lower(src, &[("y", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Bin { .. })
                    && format!("{:?}", body.stmts).contains("CallIntrinsic"),
                "impure shift count must keep call for {src}: {ret:?}"
            );
        }
        for src in [
            "return (x & 1) | 3;",
            "return 3 | (x & 1);",
            "return (1 & x) | 3;",
            "return (x & 6) | 6;",
        ] {
            let body = lower(src, &[("x", IrType::I32)]);
            let Some(TypedStmt::Return(Some(ret))) = body.stmts.first() else {
                panic!("expected return for {src}");
            };
            assert!(
                matches!(&ret.kind, ExprKind::Int(_)),
                "subsumed mask must fold to the constant for {src}: {ret:?}"
            );
        }
        let kept_mask = lower("return (x & 4) | 3;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = kept_mask.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            !matches!(&ret.kind, ExprKind::Int(3)),
            "(x & 4) | 3 must not fold to 3: {ret:?}"
        );
        let impure_mask = lower("return (Math.imul(x, 1) & 1) | 3;", &[("x", IrType::I32)]);
        let Some(TypedStmt::Return(Some(ret))) = impure_mask.stmts.first() else {
            panic!("expected return");
        };
        assert!(
            matches!(&ret.kind, ExprKind::Bin { .. })
                && format!("{:?}", impure_mask.stmts).contains("CallIntrinsic"),
            "impure masked base must keep the call: {ret:?}"
        );
    }
}
