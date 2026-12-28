// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Soundness analysis and backend-agnostic IR optimization passes: closed-shape escape
//! propagation, interprocedural call-graph tier propagation, and dominator-based redundant guard
//! elimination.

use rustc_hash::FxHashSet;

use crate::ir::{FnIr, GuardKind, InstKind, ModuleIr, ValueId};
use crate::typed_hir::TypedStmt;
use crate::types::{IrType, Tier};

/// Runs soundness propagation, escape checks, integer return narrowing, and guard elimination.
pub fn analyze_and_optimize(module: &mut ModuleIr) {
    downgrade_open_shape_params(module);
    propagate_call_tiers(module);
    narrow_integer_returns(module);
    let mut eliminated = 0usize;
    let mut t1 = 0usize;
    let mut t2 = 0usize;
    let mut t3 = 0usize;
    for f in &mut module.functions {
        eliminated += eliminate_redundant_guards(f);
        for b in &f.blocks {
            for inst in &b.insts {
                match inst.tier {
                    Tier::Tier1Proven => t1 += 1,
                    Tier::Tier2Guarded => t2 += 1,
                    Tier::Tier3Dynamic => t3 += 1,
                }
            }
        }
    }
    module.report.tier1_sites = t1;
    module.report.tier2_sites = t2;
    module.report.tier3_sites = t3;
    module.report.guards_eliminated = eliminated;
}

/// Downgrades any parameter typed as an open (escaped) struct shape from Tier 1 to Tier 2.
fn downgrade_open_shape_params(module: &mut ModuleIr) {
    let open: FxHashSet<String> = module
        .shapes
        .iter()
        .filter(|s| !s.closed)
        .map(|s| s.name.clone())
        .collect();
    if open.is_empty() {
        return;
    }
    for f in &mut module.functions {
        for (_, ty, tier) in &mut f.params {
            if let IrType::Struct(name) = ty
                && open.contains(name)
                && *tier == Tier::Tier1Proven
            {
                *tier = Tier::Tier2Guarded;
                f.has_unsafe_boundary = true;
            }
        }
    }
}

/// If a function with unsafe boundaries calls an internal helper, keep guards on that helper's
/// params only if the caller itself has Tier 3 (`any`) escapes; otherwise internal helpers stay
/// Tier 1 once callers validate at their own boundaries.
fn propagate_call_tiers(module: &mut ModuleIr) {
    let untyped_callers: Vec<Vec<String>> = module
        .functions
        .iter()
        .filter(|f| f.params.iter().any(|(_, t, _)| !t.is_known()))
        .map(|f| f.calls_to.clone())
        .collect();
    let tainted: FxHashSet<String> = untyped_callers.into_iter().flatten().collect();
    if tainted.is_empty() {
        return;
    }
    for f in &mut module.functions {
        if tainted.contains(&f.name) && !f.exported {
            for (_, ty, tier) in &mut f.params {
                if ty.is_known() && *tier == Tier::Tier1Proven {
                    *tier = Tier::Tier2Guarded;
                }
            }
            f.has_unsafe_boundary = true;
        }
    }
}

/// Narrows `FnIr.ret` from `F64` to `I32` when every return expression in `typed_body` is `I32`.
fn narrow_integer_returns(module: &mut ModuleIr) {
    for f in &mut module.functions {
        if f.ret != IrType::F64 {
            continue;
        }
        let Some(body) = &f.typed_body else {
            continue;
        };
        let mut saw_ret = false;
        let mut all_i32 = true;
        check_returns_i32(&body.stmts, &mut saw_ret, &mut all_i32);
        if saw_ret && all_i32 {
            f.ret = IrType::I32;
        }
    }
}

fn check_returns_i32(stmts: &[TypedStmt], saw_ret: &mut bool, all_i32: &mut bool) {
    for s in stmts {
        match s {
            TypedStmt::Return(Some(e)) => {
                *saw_ret = true;
                if e.ty != IrType::I32 {
                    *all_i32 = false;
                }
            }
            TypedStmt::Return(None) => *all_i32 = false,
            TypedStmt::If {
                then_body,
                else_body,
                ..
            } => {
                check_returns_i32(then_body, saw_ret, all_i32);
                check_returns_i32(else_body, saw_ret, all_i32);
            }
            TypedStmt::While { body, .. } => check_returns_i32(body, saw_ret, all_i32),
            _ => {}
        }
    }
}

/// Eliminates duplicate `Guard` instructions on the same `(ValueId, GuardKind)` within a block
/// and eliminates guards on `Tier1Proven` values.
fn eliminate_redundant_guards(f: &mut FnIr) -> usize {
    let mut eliminated = 0usize;
    for b in &mut f.blocks {
        let mut seen: Vec<(ValueId, GuardKind)> = Vec::new();
        for inst in &mut b.insts {
            let InstKind::Guard {
                kind,
                val,
                eliminated: flag,
                ..
            } = &mut inst.kind
            else {
                continue;
            };
            let redundant =
                inst.tier == Tier::Tier1Proven || seen.iter().any(|(v, k)| v == val && k == kind);
            if redundant {
                *flag = true;
                eliminated += 1;
            } else {
                seen.push((*val, kind.clone()));
            }
        }
    }
    eliminated
}
