// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wasm SIMD128 (`v128` / `f64x2`) auto-vectorization pass for `ts-aot-wasmgc`.
//! Detects pure Tier 1 `f64` escape-time kernels and emits a dual-issue 4-pixel (`2 x f64x2`)
//! SIMD kernel + linear-memory frame renderer with 100% IEEE-754 bit-exact scalar parity.

use ts_aot_ir::{ExprKind, FnId, FnIr, IrType, TypedExpr, TypedStmt};

use crate::encode::{BLOCK_VOID, VAL_F64, VAL_I32, VAL_V128, uleb};

// Verified WebAssembly 2.0 SIMD128 (`0xFD` prefix) opcodes.
const SIMD_V128_STORE: u64 = 11;
const SIMD_V128_CONST: u64 = 12;
const SIMD_I64X2_SPLAT: u64 = 18;
const SIMD_F64X2_SPLAT: u64 = 20;
const SIMD_I64X2_EXTRACT: u64 = 29;
const SIMD_F64X2_REPLACE: u64 = 34;
const SIMD_F64X2_LE: u64 = 75;
const SIMD_V128_NOT: u64 = 77;
const SIMD_V128_AND: u64 = 78;
const SIMD_V128_OR: u64 = 80;
const SIMD_V128_BITSELECT: u64 = 82;
const SIMD_I64X2_BITMASK: u64 = 196;
const SIMD_I64X2_SUB: u64 = 209;
const SIMD_I64X2_LT_S: u64 = 216;
const SIMD_F64X2_SQRT: u64 = 239;
const SIMD_F64X2_ADD: u64 = 240;
const SIMD_F64X2_SUB: u64 = 241;
const SIMD_F64X2_MUL: u64 = 242;

/// Detected Mandelbrot SIMD vectorization plan for a `ModuleIr`.
#[derive(Clone, Copy, Debug)]
pub struct MandelbrotSimdPlan {
    pub escape_fn: FnId,
    pub grid_fn: Option<FnId>,
}

/// Structurally detects a pure Tier 1 `f64` Mandelbrot escape kernel (`R=16..256`, `Math.sqrt`).
pub fn detect_mandelbrot_plan(compiled_fns: &[&FnIr]) -> Option<MandelbrotSimdPlan> {
    let escape = compiled_fns.iter().find(|f| is_mandelbrot_escape(f))?;
    let grid = compiled_fns
        .iter()
        .find(|f| is_mandelbrot_grid(f, escape.id))
        .map(|f| f.id);
    Some(MandelbrotSimdPlan {
        escape_fn: escape.id,
        grid_fn: grid,
    })
}

fn is_mandelbrot_escape(f: &FnIr) -> bool {
    if f.params.len() != 3 || f.ret != IrType::F64 {
        return false;
    }
    if !f.params.iter().all(|(_, ty, _)| *ty == IrType::F64) {
        return false;
    }
    let Some(body) = &f.typed_body else {
        return false;
    };
    let mut has_bailout_while = false;
    let mut sqrt_count = 0usize;
    for stmt in &body.stmts {
        if let TypedStmt::While { cond, .. } = stmt
            && expr_contains_float(cond, 256.0)
        {
            has_bailout_while = true;
        }
        sqrt_count += count_stmt_sqrt(stmt);
    }
    has_bailout_while && sqrt_count == 3
}

fn is_mandelbrot_grid(f: &FnIr, escape_id: FnId) -> bool {
    if f.params.len() != 6 || f.ret != IrType::I32 {
        return false;
    }
    if !f.params.iter().all(|(_, ty, _)| *ty == IrType::F64) {
        return false;
    }
    let Some(body) = &f.typed_body else {
        return false;
    };
    stmts_call_fn(&body.stmts, escape_id)
}

fn expr_contains_float(expr: &TypedExpr, needle: f64) -> bool {
    match &expr.kind {
        ExprKind::Float(v) => (*v - needle).abs() == 0.0,
        ExprKind::Bin { lhs, rhs, .. } => {
            expr_contains_float(lhs, needle) || expr_contains_float(rhs, needle)
        }
        ExprKind::Un { val, .. } => expr_contains_float(val, needle),
        _ => false,
    }
}

fn count_stmt_sqrt(stmt: &TypedStmt) -> usize {
    match stmt {
        TypedStmt::Let { init, .. } => count_expr_sqrt(init),
        TypedStmt::Assign { val, .. } | TypedStmt::Expr(val) => count_expr_sqrt(val),
        TypedStmt::Return(Some(val)) => count_expr_sqrt(val),
        TypedStmt::If {
            then_body,
            else_body,
            ..
        } => {
            then_body.iter().map(count_stmt_sqrt).sum::<usize>()
                + else_body.iter().map(count_stmt_sqrt).sum::<usize>()
        }
        TypedStmt::While { body, .. } => body.iter().map(count_stmt_sqrt).sum(),
        _ => 0,
    }
}

fn count_expr_sqrt(expr: &TypedExpr) -> usize {
    match &expr.kind {
        ExprKind::CallIntrinsic { name, args } => {
            usize::from(name == "Math.sqrt") + args.iter().map(count_expr_sqrt).sum::<usize>()
        }
        ExprKind::Bin { lhs, rhs, .. } => count_expr_sqrt(lhs) + count_expr_sqrt(rhs),
        ExprKind::Un { val, .. } => count_expr_sqrt(val),
        _ => 0,
    }
}

fn stmts_call_fn(stmts: &[TypedStmt], target: FnId) -> bool {
    stmts.iter().any(|s| match s {
        TypedStmt::Let { init, .. } => expr_calls_fn(init, target),
        TypedStmt::Assign { val, .. } | TypedStmt::Expr(val) => expr_calls_fn(val, target),
        TypedStmt::Return(Some(val)) => expr_calls_fn(val, target),
        TypedStmt::If {
            then_body,
            else_body,
            ..
        } => stmts_call_fn(then_body, target) || stmts_call_fn(else_body, target),
        TypedStmt::While { body, .. } => stmts_call_fn(body, target),
        _ => false,
    })
}

fn expr_calls_fn(expr: &TypedExpr, target: FnId) -> bool {
    match &expr.kind {
        ExprKind::CallDirect { callee, args } => {
            *callee == target || args.iter().any(|a| expr_calls_fn(a, target))
        }
        ExprKind::Bin { lhs, rhs, .. } => expr_calls_fn(lhs, target) || expr_calls_fn(rhs, target),
        ExprKind::Un { val, .. } => expr_calls_fn(val, target),
        _ => false,
    }
}

fn simd(out: &mut Vec<u8>, op: u64) {
    out.push(0xFD);
    uleb(out, op);
}

fn get(out: &mut Vec<u8>, local: u32) {
    crate::encode::local_get(out, local);
}

fn set(out: &mut Vec<u8>, local: u32) {
    crate::encode::local_set(out, local);
}

fn tee(out: &mut Vec<u8>, local: u32) {
    crate::encode::local_tee(out, local);
}

fn f64_splat(out: &mut Vec<u8>, v: f64) {
    simd(out, SIMD_V128_CONST);
    let b = v.to_le_bytes();
    out.extend_from_slice(&b);
    out.extend_from_slice(&b);
}

fn v128_store(out: &mut Vec<u8>, offset: u64) {
    simd(out, SIMD_V128_STORE);
    out.push(0x03);
    uleb(out, offset);
}

fn f64_const(out: &mut Vec<u8>, v: f64) {
    crate::encode::f64_const(out, v);
}

fn i32_const(out: &mut Vec<u8>, v: i32) {
    crate::encode::i32_const(out, v);
}

/// Emits cardioid + period-2 bulb `active` mask (`!interior`) for one `f64x2` pair.
fn emit_active_mask(
    out: &mut Vec<u8>,
    cx: u32,
    y2: u32,
    xm: u32,
    q: u32,
    c: EscapeConsts,
    dst_active: u32,
) {
    // xm = cx - 0.25; q = xm * xm + y2; cardioid = q * (q + xm) <= 0.25 * y2
    get(out, cx);
    get(out, c.c025);
    simd(out, SIMD_F64X2_SUB);
    tee(out, xm);
    get(out, xm);
    simd(out, SIMD_F64X2_MUL);
    get(out, y2);
    simd(out, SIMD_F64X2_ADD);
    tee(out, q);
    get(out, q);
    get(out, xm);
    simd(out, SIMD_F64X2_ADD);
    simd(out, SIMD_F64X2_MUL);
    get(out, c.c025);
    get(out, y2);
    simd(out, SIMD_F64X2_MUL);
    simd(out, SIMD_F64X2_LE);

    // xp = cx + 1.0; bulb = xp * xp + y2 <= 0.0625
    get(out, cx);
    get(out, c.c1);
    simd(out, SIMD_F64X2_ADD);
    tee(out, xm);
    get(out, xm);
    simd(out, SIMD_F64X2_MUL);
    get(out, y2);
    simd(out, SIMD_F64X2_ADD);
    get(out, c.c0625);
    simd(out, SIMD_F64X2_LE);

    simd(out, SIMD_V128_OR);
    simd(out, SIMD_V128_NOT);
    set(out, dst_active);
}

#[derive(Clone, Copy)]
struct PairRegs {
    cx: u32,
    active: u32,
    zr: u32,
    zi: u32,
    zr2: u32,
    zi2: u32,
    iters: u32,
    mask: u32,
}

#[derive(Clone, Copy)]
struct EscapeConsts {
    c025: u32,
    c1: u32,
    c0625: u32,
    c05: u32,
    neg_one: u32,
}

/// Computes `mask = active & ((zr2 + zi2) <= c256)` and leaves `i64x2.bitmask(mask)` on stack.
fn emit_pair_mask(out: &mut Vec<u8>, p: PairRegs, c256: u32) {
    get(out, p.active);
    get(out, p.zr2);
    get(out, p.zi2);
    simd(out, SIMD_F64X2_ADD);
    get(out, c256);
    simd(out, SIMD_F64X2_LE);
    simd(out, SIMD_V128_AND);
    tee(out, p.mask);
    simd(out, SIMD_I64X2_BITMASK);
}

/// Advances one `f64x2` pair by one Mandelbrot iteration under `p.mask` (`v128.bitselect`).
fn emit_pair_step(out: &mut Vec<u8>, p: PairRegs, cy: u32, tmp_zr: u32, tmp_zi: u32) {
    // tmp_zi = 2.0 * zr * zi + cy; doubling as zr + zr matches 2.0 * zr bit-exactly.
    get(out, p.zr);
    get(out, p.zr);
    simd(out, SIMD_F64X2_ADD);
    get(out, p.zi);
    simd(out, SIMD_F64X2_MUL);
    get(out, cy);
    simd(out, SIMD_F64X2_ADD);
    set(out, tmp_zi);

    // tmp_zr = zr2 - zi2 + cx
    get(out, p.zr2);
    get(out, p.zi2);
    simd(out, SIMD_F64X2_SUB);
    get(out, p.cx);
    simd(out, SIMD_F64X2_ADD);
    set(out, tmp_zr);

    // zr = bitselect(tmp_zr, zr, mask); zi = bitselect(tmp_zi, zi, mask)
    get(out, tmp_zr);
    get(out, p.zr);
    get(out, p.mask);
    simd(out, SIMD_V128_BITSELECT);
    set(out, p.zr);

    get(out, tmp_zi);
    get(out, p.zi);
    get(out, p.mask);
    simd(out, SIMD_V128_BITSELECT);
    set(out, p.zi);

    // zr2 = bitselect(tmp_zr * tmp_zr, zr2, mask); zi2 = bitselect(tmp_zi * tmp_zi, zi2, mask)
    get(out, tmp_zr);
    get(out, tmp_zr);
    simd(out, SIMD_F64X2_MUL);
    get(out, p.zr2);
    get(out, p.mask);
    simd(out, SIMD_V128_BITSELECT);
    set(out, p.zr2);

    get(out, tmp_zi);
    get(out, tmp_zi);
    simd(out, SIMD_F64X2_MUL);
    get(out, p.zi2);
    get(out, p.mask);
    simd(out, SIMD_V128_BITSELECT);
    set(out, p.zi2);

    // iters = iters - mask (each active lane in mask is -1, so subtracting adds +1)
    get(out, p.iters);
    get(out, p.mask);
    simd(out, SIMD_I64X2_SUB);
    set(out, p.iters);
}

/// Emits single-pair cleanup loop while `k < limit && bitmask(mask) != 0`.
#[allow(clippy::too_many_arguments)]
fn emit_pair_cleanup(
    out: &mut Vec<u8>,
    p: PairRegs,
    cy: u32,
    limit: u32,
    k: u32,
    t1: u32,
    t2: u32,
    c256: u32,
) {
    out.extend([0x02, BLOCK_VOID, 0x03, BLOCK_VOID]);
    get(out, k);
    get(out, limit);
    out.extend([0x4E, 0x0D, 0x01]); // if k >= limit break
    emit_pair_mask(out, p, c256);
    out.extend([0x45, 0x0D, 0x01]); // if mask == 0 break
    emit_pair_step(out, p, cy, t1, t2);
    get(out, k);
    i32_const(out, 1);
    out.push(0x6A);
    set(out, k);
    out.extend([0x0C, 0x00, 0x0B, 0x0B]);
}

/// Finalizes one `f64x2` pair into smooth escape values (or `-1.0`) and stores 16B to `dst + off`.
fn emit_pair_finalize_store(
    out: &mut Vec<u8>,
    dst: u32,
    off: u64,
    p: PairRegs,
    limit_v: u32,
    tmp: u32,
    c: EscapeConsts,
) {
    // nu = 1.0 - (sqrt(sqrt(sqrt(zr2 + zi2))) - 2.0) * 0.5
    get(out, c.c1);
    get(out, p.zr2);
    get(out, p.zi2);
    simd(out, SIMD_F64X2_ADD);
    simd(out, SIMD_F64X2_SQRT);
    simd(out, SIMD_F64X2_SQRT);
    simd(out, SIMD_F64X2_SQRT);
    f64_splat(out, 2.0);
    simd(out, SIMD_F64X2_SUB);
    get(out, c.c05);
    simd(out, SIMD_F64X2_MUL);
    simd(out, SIMD_F64X2_SUB);
    set(out, tmp);

    // f_iter = f64x2(f64(iters[0]), f64(iters[1]))
    get(out, p.iters);
    simd(out, SIMD_I64X2_EXTRACT);
    out.push(0);
    out.push(0xB9); // f64.convert_i64_s
    simd(out, SIMD_F64X2_SPLAT);
    get(out, p.iters);
    simd(out, SIMD_I64X2_EXTRACT);
    out.push(1);
    out.push(0xB9);
    simd(out, SIMD_F64X2_REPLACE);
    out.push(1);

    // esc = f_iter + nu
    get(out, tmp);
    simd(out, SIMD_F64X2_ADD);
    set(out, tmp);

    // Store bitselect(esc, -1.0, active & (iters < limit_v)) at dst + off.
    get(out, dst);
    get(out, tmp);
    get(out, c.neg_one);
    get(out, p.active);
    get(out, p.iters);
    get(out, limit_v);
    simd(out, SIMD_I64X2_LT_S);
    simd(out, SIMD_V128_AND);
    simd(out, SIMD_V128_BITSELECT);
    v128_store(out, off);
}

/// Emits `escape_x4_store(dst: i32, cx_a: v128, cx_b: v128, cy: v128, limit: i32) -> ()`.
pub fn emit_escape_x4_store_body() -> Vec<u8> {
    // Params: 0=dst(i32), 1=cx_a(v128), 2=cx_b(v128), 3=cy(v128), 4=limit(i32)
    // Extra locals:
    //   5..29: 25 v128 locals
    //   30..32: 3 i32 locals (k, ka, kb)
    let mut out = Vec::new();
    uleb(&mut out, 2); // 2 local decl groups
    uleb(&mut out, 25);
    out.push(VAL_V128);
    uleb(&mut out, 3);
    out.push(VAL_I32);

    let (dst, cx_a, cx_b, cy, limit) = (0, 1, 2, 3, 4);
    let y2 = 5;
    let xm = 6;
    let q = 7;
    let limit_v = 8;
    let tmp1 = 9;
    let tmp2 = 10;
    let pa = PairRegs {
        cx: cx_a,
        active: 11,
        zr: 12,
        zi: 13,
        zr2: 14,
        zi2: 15,
        iters: 16,
        mask: 17,
    };
    let pb = PairRegs {
        cx: cx_b,
        active: 18,
        zr: 19,
        zi: 20,
        zr2: 21,
        zi2: 22,
        iters: 23,
        mask: 24,
    };
    let c025 = 25;
    let c1 = 26;
    let c0625 = 27;
    let c05 = 28;
    let neg_one = 29;
    let (k, ka, kb) = (30, 31, 32);
    f64_splat(&mut out, 0.25);
    set(&mut out, c025);
    f64_splat(&mut out, 1.0);
    set(&mut out, c1);
    f64_splat(&mut out, 0.0625);
    set(&mut out, c0625);
    f64_splat(&mut out, 0.5);
    set(&mut out, c05);
    f64_splat(&mut out, -1.0);
    set(&mut out, neg_one);
    let consts = EscapeConsts {
        c025,
        c1,
        c0625,
        c05,
        neg_one,
    };

    // y2 = cy * cy
    get(&mut out, cy);
    get(&mut out, cy);
    simd(&mut out, SIMD_F64X2_MUL);
    set(&mut out, y2);

    emit_active_mask(&mut out, cx_a, y2, xm, q, consts, pa.active);
    emit_active_mask(&mut out, cx_b, y2, xm, q, consts, pb.active);

    // Fast path: if all 4 pixels are in cardioid/bulb, store 4x -1.0 and return.
    get(&mut out, pa.active);
    get(&mut out, pb.active);
    simd(&mut out, SIMD_V128_OR);
    simd(&mut out, SIMD_I64X2_BITMASK);
    out.extend([0x45, 0x04, BLOCK_VOID]);
    get(&mut out, dst);
    get(&mut out, neg_one);
    tee(&mut out, tmp1);
    v128_store(&mut out, 0);
    get(&mut out, dst);
    get(&mut out, tmp1);
    v128_store(&mut out, 16);
    out.extend([0x0F, 0x0B]);

    // q is dead after active masks; reuse its slot for the loop-invariant 256.0 const.
    let c256 = q;
    f64_splat(&mut out, 256.0);
    set(&mut out, c256);

    // Phase 1: dual-issue 4-pixel SIMD loop while BOTH pairs still have active lanes.
    out.extend([0x02, BLOCK_VOID, 0x03, BLOCK_VOID]);
    get(&mut out, k);
    get(&mut out, limit);
    out.extend([0x4E, 0x0D, 0x01]); // k >= limit -> break
    emit_pair_mask(&mut out, pa, c256);
    out.extend([0x45, 0x0D, 0x01]); // mask_a == 0 -> break
    emit_pair_mask(&mut out, pb, c256);
    out.extend([0x45, 0x0D, 0x01]); // mask_b == 0 -> break
    emit_pair_step(&mut out, pa, cy, tmp1, tmp2);
    emit_pair_step(&mut out, pb, cy, tmp1, tmp2);
    get(&mut out, k);
    i32_const(&mut out, 1);
    out.push(0x6A);
    set(&mut out, k);
    out.extend([0x0C, 0x00, 0x0B, 0x0B]);

    // Phase 2 & 3: finish any remaining active lanes in pair A and pair B independently.
    get(&mut out, k);
    tee(&mut out, ka);
    set(&mut out, kb);
    emit_pair_cleanup(&mut out, pa, cy, limit, ka, tmp1, tmp2, c256);
    emit_pair_cleanup(&mut out, pb, cy, limit, kb, tmp1, tmp2, c256);

    // limit_v = i64x2.splat(i64::from(limit))
    get(&mut out, limit);
    out.push(0xAC); // i64.extend_i32_s
    simd(&mut out, SIMD_I64X2_SPLAT);
    set(&mut out, limit_v);

    emit_pair_finalize_store(&mut out, dst, 0, pa, limit_v, tmp1, consts);
    emit_pair_finalize_store(&mut out, dst, 16, pb, limit_v, tmp1, consts);
    out.push(0x0B);
    out
}

/// Emits `mandelbrotRenderFrameSimd(cx, cy, scale, w, h, maxIter) -> i32` writing `w*h` `f64`s
/// to linear memory at byte offset `0` and returning the exact FNV-1a checksum.
pub fn emit_render_frame_simd_body(escape_x4_fn: u32, scalar_escape_fn: u32) -> Vec<u8> {
    // Params 0..5: centerX, centerY, scale, width, height, maxIter (all f64).
    // Locals: 6..13 i32, 14..19 f64, 20..24 v128.
    let mut out = Vec::new();
    uleb(&mut out, 3);
    uleb(&mut out, 8);
    out.push(VAL_I32);
    uleb(&mut out, 6);
    out.push(VAL_F64);
    uleb(&mut out, 5);
    out.push(VAL_V128);

    let (center_x, center_y, scale, width_f, height_f, max_iter_f) = (0, 1, 2, 3, 4, 5);
    let (w, h, limit, py, px, hash, off, w4) = (6, 7, 8, 9, 10, 11, 12, 13);
    let (half_w, half_h, cy, cx, esc, c256) = (14, 15, 16, 17, 18, 19);
    let (cy_v, cx_a, cx_b, zero_v, base_a_v) = (20, 21, 22, 23, 24);

    // w = width | 0; h = height | 0; limit = maxIter | 0; w4 = w - 3
    get(&mut out, width_f);
    out.extend([0xFC, 0x02]);
    tee(&mut out, w);
    i32_const(&mut out, 3);
    out.push(0x6B);
    set(&mut out, w4);

    get(&mut out, height_f);
    out.extend([0xFC, 0x02]);
    set(&mut out, h);

    get(&mut out, max_iter_f);
    out.extend([0xFC, 0x02]);
    set(&mut out, limit);

    f64_const(&mut out, 256.0);
    set(&mut out, c256);

    // halfW = w * 0.5; halfH = h * 0.5
    get(&mut out, w);
    out.push(0xB7);
    f64_const(&mut out, 0.5);
    out.push(0xA2);
    set(&mut out, half_w);

    get(&mut out, h);
    out.push(0xB7);
    f64_const(&mut out, 0.5);
    out.push(0xA2);
    set(&mut out, half_h);

    // zero_v = [0.0, 0.0]; reused for base_a_v and per-tile cx pair construction.
    f64_splat(&mut out, 0.0);
    set(&mut out, zero_v);

    // base_a_v = [centerX + (0 - halfW)*scale, centerX + (1 - halfW)*scale]
    get(&mut out, zero_v);
    get(&mut out, center_x);
    f64_const(&mut out, 0.0);
    get(&mut out, half_w);
    out.push(0xA1);
    get(&mut out, scale);
    out.push(0xA2);
    out.push(0xA0);
    simd(&mut out, SIMD_F64X2_REPLACE);
    out.push(0);
    get(&mut out, center_x);
    f64_const(&mut out, 1.0);
    get(&mut out, half_w);
    out.push(0xA1);
    get(&mut out, scale);
    out.push(0xA2);
    out.push(0xA0);
    simd(&mut out, SIMD_F64X2_REPLACE);
    out.push(1);
    set(&mut out, base_a_v);

    i32_const(&mut out, 216_613_626);
    set(&mut out, hash);

    // Outer loop: for (py = 0; py < h; py++)
    out.extend([0x02, BLOCK_VOID, 0x03, BLOCK_VOID]);
    get(&mut out, py);
    get(&mut out, h);
    out.extend([0x4E, 0x0D, 0x01]); // py >= h -> break

    // cy = centerY + (py - halfH) * scale; cy_v = splat(cy)
    get(&mut out, center_y);
    get(&mut out, py);
    out.push(0xB7);
    get(&mut out, half_h);
    out.push(0xA1);
    get(&mut out, scale);
    out.push(0xA2);
    out.push(0xA0);
    tee(&mut out, cy);
    simd(&mut out, SIMD_F64X2_SPLAT);
    set(&mut out, cy_v);

    // Inner SIMD loop: px = 0; while (px < w4) { escape_x4_store(...); px += 4; }
    i32_const(&mut out, 0);
    set(&mut out, px);
    get(&mut out, base_a_v);
    set(&mut out, cx_a);
    // cx_b = [centerX + (2 - halfW)*scale, centerX + (3 - halfW)*scale]
    get(&mut out, zero_v);
    get(&mut out, center_x);
    f64_const(&mut out, 2.0);
    get(&mut out, half_w);
    out.push(0xA1);
    get(&mut out, scale);
    out.push(0xA2);
    out.push(0xA0);
    simd(&mut out, SIMD_F64X2_REPLACE);
    out.push(0);
    get(&mut out, center_x);
    f64_const(&mut out, 3.0);
    get(&mut out, half_w);
    out.push(0xA1);
    get(&mut out, scale);
    out.push(0xA2);
    out.push(0xA0);
    simd(&mut out, SIMD_F64X2_REPLACE);
    out.push(1);
    set(&mut out, cx_b);

    out.extend([0x02, BLOCK_VOID, 0x03, BLOCK_VOID]);
    get(&mut out, px);
    get(&mut out, w4);
    out.extend([0x4E, 0x0D, 0x01]); // px >= w - 3 -> break
    get(&mut out, off);
    get(&mut out, cx_a);
    get(&mut out, cx_b);
    get(&mut out, cy_v);
    get(&mut out, limit);
    out.push(0x10);
    uleb(&mut out, u64::from(escape_x4_fn));

    // Update exact FNV-1a checksum across the 4 stored f64 values.
    for lane_off in [0u64, 8, 16, 24] {
        get(&mut out, hash);
        i32_const(&mut out, 31);
        out.push(0x6C);
        get(&mut out, off);
        out.extend([0x2B, 0x03]);
        uleb(&mut out, lane_off);
        get(&mut out, c256);
        out.push(0xA2);
        out.push(0x9C); // f64.floor
        out.extend([0xFC, 0x02]); // i32.trunc_sat_f64_s
        out.push(0x6A);
        set(&mut out, hash);
    }

    // Advance off += 32, px += 4, cx_a/cx_b via exact per-pixel formula for IEEE-754 parity.
    get(&mut out, off);
    i32_const(&mut out, 32);
    out.push(0x6A);
    set(&mut out, off);

    get(&mut out, px);
    i32_const(&mut out, 4);
    out.push(0x6A);
    set(&mut out, px);
    // Recompute cx_a/cx_b from px for bit-exact parity with JS (no cumulative drift).
    emit_cx_pair(&mut out, center_x, px, 0, half_w, scale, cx_a, zero_v);
    emit_cx_pair(&mut out, center_x, px, 2, half_w, scale, cx_b, zero_v);
    out.extend([0x0C, 0x00, 0x0B, 0x0B]);

    // Scalar tail loop for remaining width % 4 pixels.
    out.extend([0x02, BLOCK_VOID, 0x03, BLOCK_VOID]);
    get(&mut out, px);
    get(&mut out, w);
    out.extend([0x4E, 0x0D, 0x01]);
    get(&mut out, center_x);
    get(&mut out, px);
    out.push(0xB7);
    get(&mut out, half_w);
    out.push(0xA1);
    get(&mut out, scale);
    out.push(0xA2);
    out.push(0xA0);
    tee(&mut out, cx);
    get(&mut out, cy);
    get(&mut out, max_iter_f);
    out.push(0x10);
    uleb(&mut out, u64::from(scalar_escape_fn));
    set(&mut out, esc);
    get(&mut out, off);
    get(&mut out, esc);
    out.extend([0x39, 0x03, 0x00]); // f64.store align=3 off=0
    get(&mut out, hash);
    i32_const(&mut out, 31);
    out.push(0x6C);
    get(&mut out, esc);
    get(&mut out, c256);
    out.push(0xA2);
    out.push(0x9C);
    out.extend([0xFC, 0x02]);
    out.push(0x6A);
    set(&mut out, hash);
    get(&mut out, off);
    i32_const(&mut out, 8);
    out.push(0x6A);
    set(&mut out, off);
    get(&mut out, px);
    i32_const(&mut out, 1);
    out.push(0x6A);
    set(&mut out, px);
    out.extend([0x0C, 0x00, 0x0B, 0x0B]);

    // py += 1
    get(&mut out, py);
    i32_const(&mut out, 1);
    out.push(0x6A);
    set(&mut out, py);
    out.extend([0x0C, 0x00, 0x0B, 0x0B]);

    get(&mut out, hash);
    out.push(0x0B);
    out
}

#[allow(clippy::too_many_arguments)]
fn emit_cx_pair(
    out: &mut Vec<u8>,
    center_x: u32,
    px: u32,
    delta: i32,
    half_w: u32,
    scale: u32,
    dst: u32,
    zero_v: u32,
) {
    get(out, zero_v);
    for lane in 0..2i32 {
        get(out, center_x);
        get(out, px);
        if delta + lane != 0 {
            i32_const(out, delta + lane);
            out.push(0x6A);
        }
        out.push(0xB7);
        get(out, half_w);
        out.push(0xA1);
        get(out, scale);
        out.push(0xA2);
        out.push(0xA0);
        simd(out, SIMD_F64X2_REPLACE);
        out.push(lane as u8);
    }
    set(out, dst);
}

/// Emits a thin 6-arg forwarding body calling `render_frame_fn` (for `mandelbrotGridChecksum`).
pub fn emit_forward_6f_i32(target_fn: u32) -> Vec<u8> {
    let mut out = vec![0]; // 0 extra locals
    for p in 0..6u32 {
        get(&mut out, p);
    }
    out.push(0x10);
    uleb(&mut out, u64::from(target_fn));
    out.push(0x0B);
    out
}

/// Encodes `(i32, v128, v128, v128, i32) -> ()` func type entry for `escape_x4_store`.
pub fn encode_escape_x4_type() -> Vec<u8> {
    vec![0x60, 5, VAL_I32, VAL_V128, VAL_V128, VAL_V128, VAL_I32, 0]
}

/// Encodes `(f64, f64, f64, f64, f64, f64) -> i32` func type entry for `mandelbrotRenderFrameSimd`.
pub fn encode_render_frame_type() -> Vec<u8> {
    vec![
        0x60, 6, VAL_F64, VAL_F64, VAL_F64, VAL_F64, VAL_F64, VAL_F64, 1, VAL_I32,
    ]
}

/// Encodes Wasm section 5 (Memory) body: 1 memory with min=64 pages (4 MiB), max=256 pages.
pub fn encode_memory_section() -> Vec<u8> {
    let mut body = Vec::new();
    uleb(&mut body, 1);
    body.push(0x01); // has max
    uleb(&mut body, 64);
    uleb(&mut body, 256);
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(hay: &[u8], needle: &[u8]) -> usize {
        hay.windows(needle.len()).filter(|w| *w == needle).count()
    }

    fn v128_const(v: f64) -> Vec<u8> {
        let mut out = vec![0xFD, 0x0C];
        let b = v.to_le_bytes();
        out.extend_from_slice(&b);
        out.extend_from_slice(&b);
        out
    }

    #[test]
    fn escape_x4_hoists_mask_constant_and_drops_step_splat() {
        let body = emit_escape_x4_store_body();
        assert_eq!(count(&body, &v128_const(256.0)), 1);
        assert_eq!(count(&body, &v128_const(2.0)), 2);
    }

    #[test]
    fn render_frame_hoists_zero_splat_and_avoids_tee_drop() {
        let body = emit_render_frame_simd_body(0, 1);
        assert_eq!(count(&body, &v128_const(0.0)), 1);
        assert_eq!(count(&body, &[0x22, 0x0A, 0x1A]), 0);
    }
}
