// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Backend B (`wasmgc-v1`): lowers backend-agnostic `ts_aot_ir::ModuleIr` directly into a
//! browser-universal WasmGC + JS String Builtins (`.gc.wasm`) binary targeting Chrome, Safari,
//! Firefox, and Node V8 — with zero Wind or Gale runtime dependency.

pub mod encode;
pub mod simd;

use rustc_hash::FxHashMap;
use ts_aot_ir::ir::{BinOp, UnOp};
use ts_aot_ir::{
    AotBackend, ExprKind, FnId, FnIr, IrType, ModuleIr, ShapeDef, ShapeId, TypedArrayKind,
    TypedExpr, TypedStmt, append_custom_section, compile_to_ir,
};

use crate::encode::{
    BLOCK_VOID, PACKED_I8, PACKED_I16, TYPE_ARRAY, TYPE_FUNC, TYPE_STRUCT, VAL_EXTERNREF, VAL_F64,
    VAL_I32, sleb, uleb, write_ref_null, write_section, write_str,
};

/// Custom section name stamped into `.gc.wasm` modules.
pub const KS_WASMGC_ABI_SECTION: &str = "ks.wasmgc.abi";
/// Current WasmGC backend ABI version.
pub const KS_WASMGC_ABI_VERSION: u32 = 1;

/// Compiled WasmGC + JS String Builtins artifact.
#[derive(Clone, Debug)]
pub struct WasmGcArtifact {
    pub wasm: Vec<u8>,
    pub exported_fns: Vec<String>,
    pub uses_js_strings: bool,
    pub struct_count: usize,
    pub array_count: usize,
}

/// Browser-universal WasmGC + JS String Builtins backend implementing `ts_aot_ir::AotBackend`.
#[derive(Clone, Copy, Debug, Default)]
pub struct WasmGcBackend;

impl AotBackend for WasmGcBackend {
    type Artifact = WasmGcArtifact;

    fn name(&self) -> &'static str {
        "wasmgc-v1"
    }

    fn emit(&self, module: &ModuleIr) -> Result<Self::Artifact, String> {
        emit_wasmgc(module)
    }
}

/// Convenience helper: lowers TypeScript to `ModuleIr` and emits `.gc.wasm` via `WasmGcBackend`.
pub fn compile_ts_wasmgc(file: &str, ts_source: &str) -> Result<WasmGcArtifact, String> {
    let module = compile_to_ir(file, ts_source, None);
    WasmGcBackend.emit(&module)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum WasmTy {
    I32,
    F64,
    ExternRef,
    StructRef(u32),
    ArrayRef(u32),
}

impl WasmTy {
    fn encode(self, out: &mut Vec<u8>) {
        match self {
            Self::I32 => out.push(VAL_I32),
            Self::F64 => out.push(VAL_F64),
            Self::ExternRef => out.push(VAL_EXTERNREF),
            Self::StructRef(idx) | Self::ArrayRef(idx) => write_ref_null(out, idx),
        }
    }
}

struct SimdEmitInfo {
    plan: simd::MandelbrotSimdPlan,
    escape_x4_type: u32,
    render_frame_type: u32,
    escape_x4_fn: u32,
    render_frame_fn: u32,
}

struct TypeLayout {
    type_entries: Vec<Vec<u8>>,
    func_types: FxHashMap<Vec<u8>, u32>,
    shape_type: FxHashMap<ShapeId, u32>,
    array_type: FxHashMap<TypedArrayKind, u32>,
    str_len_type: Option<u32>,
    str_char_code_type: Option<u32>,
    fn_type: FxHashMap<FnId, u32>,
    fn_wasm_idx: FxHashMap<FnId, u32>,
    str_len_fn: Option<u32>,
    str_char_code_fn: Option<u32>,
    uses_js_strings: bool,
    simd: Option<SimdEmitInfo>,
}

impl TypeLayout {
    fn new(module: &ModuleIr, compiled_fns: &[&FnIr]) -> Self {
        let mut layout = Self {
            type_entries: Vec::new(),
            func_types: FxHashMap::default(),
            shape_type: FxHashMap::default(),
            array_type: FxHashMap::default(),
            str_len_type: None,
            str_char_code_type: None,
            fn_type: FxHashMap::default(),
            fn_wasm_idx: FxHashMap::default(),
            str_len_fn: None,
            str_char_code_fn: None,
            uses_js_strings: false,
            simd: None,
        };
        for shape in &module.shapes {
            if shape.closed {
                layout.register_shape(shape);
            }
        }
        for kind in [
            TypedArrayKind::Int32,
            TypedArrayKind::Float64,
            TypedArrayKind::Uint8,
            TypedArrayKind::Int16,
            TypedArrayKind::Uint16,
        ] {
            layout.register_array(kind);
        }
        layout.uses_js_strings = compiled_fns.iter().any(|f| fn_uses_strings(f));
        let mut next_fn_idx = 0u32;
        if layout.uses_js_strings {
            layout.str_len_type = Some(layout.push_func_type(&[WasmTy::ExternRef], &[WasmTy::I32]));
            layout.str_char_code_type =
                Some(layout.push_func_type(&[WasmTy::ExternRef, WasmTy::I32], &[WasmTy::I32]));
            layout.str_len_fn = Some(next_fn_idx);
            next_fn_idx += 1;
            layout.str_char_code_fn = Some(next_fn_idx);
            next_fn_idx += 1;
        }
        for f in compiled_fns {
            let params: Vec<WasmTy> = f
                .params
                .iter()
                .map(|(_, ty, _)| layout.wasm_ty(ty, module))
                .collect();
            let ret = if matches!(f.ret, IrType::Undef) {
                Vec::new()
            } else {
                vec![layout.wasm_ty(&f.ret, module)]
            };
            let tid = layout.push_func_type(&params, &ret);
            layout.fn_type.insert(f.id, tid);
            layout.fn_wasm_idx.insert(f.id, next_fn_idx);
            next_fn_idx += 1;
        }
        if let Some(plan) = simd::detect_mandelbrot_plan(compiled_fns) {
            let escape_x4_type = layout.type_entries.len() as u32;
            layout.type_entries.push(simd::encode_escape_x4_type());
            let render_frame_type = layout.type_entries.len() as u32;
            layout.type_entries.push(simd::encode_render_frame_type());
            let escape_x4_fn = next_fn_idx;
            let render_frame_fn = next_fn_idx + 1;
            layout.simd = Some(SimdEmitInfo {
                plan,
                escape_x4_type,
                render_frame_type,
                escape_x4_fn,
                render_frame_fn,
            });
        }
        layout
    }

    fn register_shape(&mut self, shape: &ShapeDef) {
        let mut entry = vec![TYPE_STRUCT];
        uleb(&mut entry, shape.fields.len() as u64);
        for (_, fty) in &shape.fields {
            match fty {
                IrType::I32 | IrType::Bool => entry.push(VAL_I32),
                IrType::Str => entry.push(VAL_EXTERNREF),
                _ => entry.push(VAL_F64),
            }
            entry.push(0x01); // mutable field
        }
        let idx = self.type_entries.len() as u32;
        self.type_entries.push(entry);
        self.shape_type.insert(shape.id, idx);
    }

    fn register_array(&mut self, kind: TypedArrayKind) {
        let mut entry = vec![TYPE_ARRAY];
        let elem = match kind {
            TypedArrayKind::Int8 | TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => {
                PACKED_I8
            }
            TypedArrayKind::Int16 | TypedArrayKind::Uint16 => PACKED_I16,
            TypedArrayKind::Int32 | TypedArrayKind::Uint32 => VAL_I32,
            TypedArrayKind::Float32 | TypedArrayKind::Float64 => VAL_F64,
        };
        entry.push(elem);
        entry.push(0x01); // mutable elements
        let idx = self.type_entries.len() as u32;
        self.type_entries.push(entry);
        self.array_type.insert(kind, idx);
    }

    fn push_func_type(&mut self, params: &[WasmTy], results: &[WasmTy]) -> u32 {
        let mut entry = vec![TYPE_FUNC];
        uleb(&mut entry, params.len() as u64);
        for &p in params {
            p.encode(&mut entry);
        }
        uleb(&mut entry, results.len() as u64);
        for &r in results {
            r.encode(&mut entry);
        }
        if let Some(&idx) = self.func_types.get(&entry) {
            return idx;
        }
        let idx = self.type_entries.len() as u32;
        self.func_types.insert(entry.clone(), idx);
        self.type_entries.push(entry);
        idx
    }

    fn wasm_ty(&self, ty: &IrType, module: &ModuleIr) -> WasmTy {
        match ty {
            IrType::I32 | IrType::Bool => WasmTy::I32,
            IrType::Str => WasmTy::ExternRef,
            IrType::Struct(name) => module
                .shape_by_name
                .get(name)
                .and_then(|sid| self.shape_type.get(sid).copied())
                .map_or(WasmTy::ExternRef, WasmTy::StructRef),
            IrType::TypedArray(kind) => self
                .array_type
                .get(kind)
                .copied()
                .map_or(WasmTy::ExternRef, WasmTy::ArrayRef),
            _ => WasmTy::F64,
        }
    }
}

fn fn_uses_strings(f: &FnIr) -> bool {
    f.params.iter().any(|(_, t, _)| *t == IrType::Str)
        || f.ret == IrType::Str
        || f.typed_body
            .as_ref()
            .is_some_and(|b| b.locals.contains(&IrType::Str))
}

fn emit_wasmgc(module: &ModuleIr) -> Result<WasmGcArtifact, String> {
    let compiled_fns: Vec<&FnIr> = module
        .functions
        .iter()
        .filter(|f| f.typed_body.is_some())
        .collect();
    let layout = TypeLayout::new(module, &compiled_fns);

    let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();

    // Section 1: Type section
    let mut type_sec = Vec::new();
    uleb(&mut type_sec, layout.type_entries.len() as u64);
    for entry in &layout.type_entries {
        type_sec.extend_from_slice(entry);
    }
    write_section(&mut wasm, 1, &type_sec);

    // Section 2: Import section (`wasm:js-string` builtins when strings are used)
    if layout.uses_js_strings {
        let mut imp_sec = Vec::new();
        uleb(&mut imp_sec, 2);
        write_str(&mut imp_sec, "wasm:js-string");
        write_str(&mut imp_sec, "length");
        imp_sec.push(0x00);
        uleb(&mut imp_sec, u64::from(layout.str_len_type.unwrap_or(0)));

        write_str(&mut imp_sec, "wasm:js-string");
        write_str(&mut imp_sec, "charCodeAt");
        imp_sec.push(0x00);
        uleb(
            &mut imp_sec,
            u64::from(layout.str_char_code_type.unwrap_or(0)),
        );
        write_section(&mut wasm, 2, &imp_sec);
    }

    // Section 3: Function section
    let extra_simd_fns = if layout.simd.is_some() { 2 } else { 0 };
    let total_defined_fns = compiled_fns.len() + extra_simd_fns;
    if total_defined_fns > 0 {
        let mut fn_sec = Vec::new();
        uleb(&mut fn_sec, total_defined_fns as u64);
        for f in &compiled_fns {
            uleb(&mut fn_sec, u64::from(layout.fn_type[&f.id]));
        }
        if let Some(si) = &layout.simd {
            uleb(&mut fn_sec, u64::from(si.escape_x4_type));
            uleb(&mut fn_sec, u64::from(si.render_frame_type));
        }
        write_section(&mut wasm, 3, &fn_sec);
    }

    // Section 5: Memory section (when SIMD frame renderer is emitted)
    if layout.simd.is_some() {
        write_section(&mut wasm, 5, &simd::encode_memory_section());
    }

    // Section 7: Export section (compiled Tier 1 functions + optional SIMD memory/renderer)
    let mut exported_fns = Vec::new();
    let extra_exports = if layout.simd.is_some() { 2 } else { 0 };
    if !compiled_fns.is_empty() || extra_exports > 0 {
        let mut exp_sec = Vec::new();
        uleb(&mut exp_sec, (compiled_fns.len() + extra_exports) as u64);
        for f in &compiled_fns {
            write_str(&mut exp_sec, &f.name);
            exp_sec.push(0x00);
            uleb(&mut exp_sec, u64::from(layout.fn_wasm_idx[&f.id]));
            exported_fns.push(f.name.clone());
        }
        if let Some(si) = &layout.simd {
            write_str(&mut exp_sec, "memory");
            exp_sec.push(0x02);
            uleb(&mut exp_sec, 0);
            write_str(&mut exp_sec, "mandelbrotRenderFrameSimd");
            exp_sec.push(0x00);
            uleb(&mut exp_sec, u64::from(si.render_frame_fn));
            exported_fns.push("mandelbrotRenderFrameSimd".to_owned());
        }
        write_section(&mut wasm, 7, &exp_sec);
    }

    // Section 10: Code section
    if total_defined_fns > 0 {
        let mut code_sec = Vec::new();
        uleb(&mut code_sec, total_defined_fns as u64);
        for f in &compiled_fns {
            let body_bytes = match &layout.simd {
                Some(si) if si.plan.grid_fn == Some(f.id) => {
                    simd::emit_forward_6f_i32(si.render_frame_fn)
                }
                _ => emit_fn_body(module, f, &layout)?,
            };
            uleb(&mut code_sec, body_bytes.len() as u64);
            code_sec.extend_from_slice(&body_bytes);
        }
        if let Some(si) = &layout.simd {
            let x4_body = simd::emit_escape_x4_store_body();
            uleb(&mut code_sec, x4_body.len() as u64);
            code_sec.extend_from_slice(&x4_body);

            let scalar_fn = layout.fn_wasm_idx[&si.plan.escape_fn];
            let frame_body = simd::emit_render_frame_simd_body(si.escape_x4_fn, scalar_fn);
            uleb(&mut code_sec, frame_body.len() as u64);
            code_sec.extend_from_slice(&frame_body);
        }
        write_section(&mut wasm, 10, &code_sec);
    }

    let mut abi_payload = Vec::new();
    uleb(&mut abi_payload, u64::from(KS_WASMGC_ABI_VERSION));
    append_custom_section(&mut wasm, KS_WASMGC_ABI_SECTION, &abi_payload);

    Ok(WasmGcArtifact {
        wasm,
        exported_fns,
        uses_js_strings: layout.uses_js_strings,
        struct_count: layout.shape_type.len(),
        array_count: layout.array_type.len(),
    })
}

fn emit_fn_body(module: &ModuleIr, f: &FnIr, layout: &TypeLayout) -> Result<Vec<u8>, String> {
    let body = f.typed_body.as_ref().ok_or("missing typed_body")?;
    let param_count = f.params.len();
    let local_types: Vec<WasmTy> = body
        .locals
        .iter()
        .map(|ty| layout.wasm_ty(ty, module))
        .collect();
    let ret_ty = if matches!(f.ret, IrType::Undef) {
        None
    } else {
        Some(layout.wasm_ty(&f.ret, module))
    };

    let mut used = vec![false; body.locals.len()];
    collect_slot_uses(&body.stmts, &mut used);
    let mut extra: Vec<(WasmTy, u32)> = Vec::new();
    for (slot, &ty) in local_types.iter().enumerate().skip(param_count) {
        if used[slot] {
            extra.push((ty, slot as u32));
        }
    }
    extra.sort_by_key(|&(ty, _)| ty);
    let mut slot_map: Vec<Option<u32>> = vec![None; body.locals.len()];
    for (slot, mapped) in slot_map.iter_mut().enumerate().take(param_count) {
        *mapped = Some(slot as u32);
    }
    for (offset, &(_, slot)) in extra.iter().enumerate() {
        slot_map[slot as usize] = Some(param_count as u32 + offset as u32);
    }

    let mut out = Vec::new();
    let mut runs: Vec<(WasmTy, u64)> = Vec::new();
    for &(ty, _) in &extra {
        if let Some((last_ty, count)) = runs.last_mut()
            && *last_ty == ty
        {
            *count += 1;
        } else {
            runs.push((ty, 1));
        }
    }
    uleb(&mut out, runs.len() as u64);
    for (ty, count) in runs {
        uleb(&mut out, count);
        ty.encode(&mut out);
    }

    let mut emitter = FnEmitter {
        module,
        layout,
        local_types: &local_types,
        slot_map: &slot_map,
        ret_ty,
        code: &mut out,
        last_set: None,
    };
    let returned = emitter.emit_stmts(&body.stmts)?;
    if let Some(rt) = ret_ty
        && !returned
    {
        emitter.emit_default(rt);
    }
    out.push(0x0B);
    Ok(out)
}

fn collect_slot_uses(stmts: &[TypedStmt], used: &mut [bool]) {
    for stmt in stmts {
        match stmt {
            TypedStmt::Let { slot, init, .. } => {
                mark_slot(used, *slot);
                collect_expr_uses(init, used);
            }
            TypedStmt::Assign { slot, val } => {
                mark_slot(used, *slot);
                collect_expr_uses(val, used);
            }
            TypedStmt::ArraySet {
                arr_slot, idx, val, ..
            } => {
                mark_slot(used, *arr_slot);
                collect_expr_uses(idx, used);
                collect_expr_uses(val, used);
            }
            TypedStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                collect_expr_uses(cond, used);
                collect_slot_uses(then_body, used);
                collect_slot_uses(else_body, used);
            }
            TypedStmt::While { cond, body } => {
                collect_expr_uses(cond, used);
                collect_slot_uses(body, used);
            }
            TypedStmt::Return(Some(e)) | TypedStmt::Expr(e) => collect_expr_uses(e, used),
            TypedStmt::Return(None) => {}
        }
    }
}

fn collect_expr_uses(expr: &TypedExpr, used: &mut [bool]) {
    match &expr.kind {
        ExprKind::Local(slot) => mark_slot(used, *slot),
        ExprKind::Bin { lhs, rhs, .. } => {
            collect_expr_uses(lhs, used);
            collect_expr_uses(rhs, used);
        }
        ExprKind::Un { val, .. } => collect_expr_uses(val, used),
        ExprKind::StructNew { fields, .. }
        | ExprKind::CallDirect { args: fields, .. }
        | ExprKind::CallIntrinsic { args: fields, .. } => {
            for field in fields {
                collect_expr_uses(field, used);
            }
        }
        ExprKind::StructGet { obj, .. } => collect_expr_uses(obj, used),
        ExprKind::TypedArrayNew { len, .. } => collect_expr_uses(len, used),
        ExprKind::TypedArrayGet { arr, idx, .. } | ExprKind::StrCharCodeAt { s: arr, idx } => {
            collect_expr_uses(arr, used);
            collect_expr_uses(idx, used);
        }
        ExprKind::TypedArrayLen { arr, .. } => collect_expr_uses(arr, used),
        ExprKind::StrLen(s) => collect_expr_uses(s, used),
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => {}
    }
}

fn mark_slot(used: &mut [bool], slot: u32) {
    if let Some(slot) = used.get_mut(slot as usize) {
        *slot = true;
    }
}

fn expr_reads_slot(expr: &TypedExpr, slot: u32) -> bool {
    match &expr.kind {
        ExprKind::Local(s) => *s == slot,
        ExprKind::Bin { lhs, rhs, .. } => expr_reads_slot(lhs, slot) || expr_reads_slot(rhs, slot),
        ExprKind::Un { val, .. } => expr_reads_slot(val, slot),
        ExprKind::StructNew { fields, .. }
        | ExprKind::CallDirect { args: fields, .. }
        | ExprKind::CallIntrinsic { args: fields, .. } => {
            fields.iter().any(|field| expr_reads_slot(field, slot))
        }
        ExprKind::StructGet { obj, .. } => expr_reads_slot(obj, slot),
        ExprKind::TypedArrayNew { len, .. } => expr_reads_slot(len, slot),
        ExprKind::TypedArrayGet { arr, idx, .. } | ExprKind::StrCharCodeAt { s: arr, idx } => {
            expr_reads_slot(arr, slot) || expr_reads_slot(idx, slot)
        }
        ExprKind::TypedArrayLen { arr, .. } => expr_reads_slot(arr, slot),
        ExprKind::StrLen(s) => expr_reads_slot(s, slot),
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => false,
    }
}

struct FnEmitter<'a> {
    module: &'a ModuleIr,
    layout: &'a TypeLayout,
    local_types: &'a [WasmTy],
    slot_map: &'a [Option<u32>],
    ret_ty: Option<WasmTy>,
    code: &'a mut Vec<u8>,
    /// Last emitted `local.set`: `(slot, opcode offset, end offset)`.
    last_set: Option<(u32, usize, usize)>,
}

impl FnEmitter<'_> {
    /// Emits statements up to an unconditional terminator; returns whether the block terminated.
    fn emit_stmts(&mut self, stmts: &[TypedStmt]) -> Result<bool, String> {
        for s in stmts {
            if self.emit_stmt(s)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn emit_stmt(&mut self, stmt: &TypedStmt) -> Result<bool, String> {
        match stmt {
            TypedStmt::Let { slot, init, .. } => {
                let dst = self.local_types[*slot as usize];
                self.emit_expr_as(init, dst)?;
                self.emit_local_set(*slot);
                Ok(false)
            }
            TypedStmt::Assign { slot, val } => {
                let dst = self.local_types[*slot as usize];
                self.emit_expr_as(val, dst)?;
                self.emit_local_set(*slot);
                Ok(false)
            }
            TypedStmt::ArraySet {
                arr_slot,
                kind,
                idx,
                val,
            } => {
                let arr_tid = self.layout.array_type[kind];
                self.emit_local_get(*arr_slot);
                self.emit_expr_as(idx, WasmTy::I32)?;
                let elem_ty = match kind {
                    TypedArrayKind::Float32 | TypedArrayKind::Float64 => WasmTy::F64,
                    _ => WasmTy::I32,
                };
                self.emit_expr_as(val, elem_ty)?;
                self.code.extend([0xFB, 0x0E]);
                uleb(self.code, u64::from(arr_tid));
                Ok(false)
            }
            TypedStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                if self.try_emit_return_if(cond, then_body, else_body)? {
                    return Ok(true);
                }
                self.emit_branch_cond(cond, false)?;
                self.code.extend([0x04, BLOCK_VOID]);
                self.emit_stmts(then_body)?;
                if !else_body.is_empty() {
                    self.code.push(0x05);
                    self.emit_stmts(else_body)?;
                }
                self.code.push(0x0B);
                Ok(false)
            }
            TypedStmt::While { cond, body } => {
                // block { loop { !cond; br_if 1; body; br 0; } }
                self.code.extend([0x02, BLOCK_VOID, 0x03, BLOCK_VOID]);
                self.emit_branch_cond(cond, true)?;
                self.code.extend([0x0D, 0x01]);
                self.emit_stmts(body)?;
                self.code.extend([0x0C, 0x00, 0x0B, 0x0B]);
                Ok(false)
            }
            TypedStmt::Return(expr) => {
                let keep = expr.as_ref().and_then(|e| {
                    let (slot, _, end) = self.last_set?;
                    (end == self.code.len() && expr_reads_slot(e, slot)).then_some(slot)
                });
                self.drop_dead_last_set(keep);
                if let (Some(rt), Some(e)) = (self.ret_ty, expr) {
                    self.emit_expr_as(e, rt)?;
                } else if let Some(rt) = self.ret_ty {
                    self.emit_default(rt);
                }
                self.code.push(0x0F);
                Ok(true)
            }
            TypedStmt::Expr(e) => {
                if !is_pure_expr(e) {
                    self.emit_expr(e)?;
                    self.code.push(0x1A);
                }
                Ok(false)
            }
        }
    }

    fn local_index(&self, slot: u32) -> u32 {
        self.slot_map
            .get(slot as usize)
            .and_then(|mapped| *mapped)
            .unwrap_or(slot)
    }

    fn emit_local_set(&mut self, slot: u32) {
        let pos = self.code.len();
        self.code.push(0x21);
        uleb(self.code, u64::from(self.local_index(slot)));
        self.last_set = Some((slot, pos, self.code.len()));
    }

    fn emit_local_get(&mut self, slot: u32) {
        if let Some((set_slot, pos, end)) = self.last_set.take()
            && set_slot == slot
            && end == self.code.len()
        {
            self.code[pos] = 0x22;
            return;
        }
        self.code.push(0x20);
        uleb(self.code, u64::from(self.local_index(slot)));
    }

    /// Replaces an adjacent `local.set` before a return with `drop` when the slot is unread.
    fn drop_dead_last_set(&mut self, keep_slot: Option<u32>) {
        let Some((slot, pos, end)) = self.last_set else {
            return;
        };
        if end != self.code.len() || keep_slot == Some(slot) {
            return;
        }
        self.last_set = None;
        self.code.truncate(pos);
        self.code.push(0x1A);
    }

    fn try_emit_return_if(
        &mut self,
        cond: &TypedExpr,
        then_body: &[TypedStmt],
        else_body: &[TypedStmt],
    ) -> Result<bool, String> {
        let (rt, block_ty) = match self.ret_ty {
            Some(WasmTy::I32) => (WasmTy::I32, VAL_I32),
            Some(WasmTy::F64) => (WasmTy::F64, VAL_F64),
            _ => return Ok(false),
        };
        let [TypedStmt::Return(Some(a))] = then_body else {
            return Ok(false);
        };
        let [TypedStmt::Return(Some(b))] = else_body else {
            return Ok(false);
        };
        self.emit_branch_cond(cond, false)?;
        self.code.extend([0x04, block_ty]);
        self.emit_expr_as(a, rt)?;
        self.code.push(0x05);
        self.emit_expr_as(b, rt)?;
        self.code.extend([0x0B, 0x0F]);
        Ok(true)
    }

    fn emit_branch_cond(&mut self, cond: &TypedExpr, invert: bool) -> Result<(), String> {
        if let Some((op, x)) = i32_zero_cmp(cond) {
            let is_eq = matches!(op, BinOp::Eq | BinOp::StrictEq);
            self.emit_expr_as(x, WasmTy::I32)?;
            if is_eq != invert {
                self.code.push(0x45);
            }
            return Ok(());
        }
        if invert {
            if let ExprKind::Un { op: UnOp::Not, val } = &cond.kind
                && is_i32ish(&val.ty)
            {
                self.emit_expr_as(val, WasmTy::I32)?;
                return Ok(());
            }
            if self.try_emit_i32_cmp(cond, true)? {
                return Ok(());
            }
            self.emit_expr_as(cond, WasmTy::I32)?;
            self.code.push(0x45);
            return Ok(());
        }
        self.emit_expr_as(cond, WasmTy::I32)?;
        Ok(())
    }

    /// Emits an i32 comparison, inverting its opcode when `invert` is set; never inverts f64.
    fn try_emit_i32_cmp(&mut self, expr: &TypedExpr, invert: bool) -> Result<bool, String> {
        let ExprKind::Bin { op, lhs, rhs } = &expr.kind else {
            return Ok(false);
        };
        if expr.ty == IrType::F64 || !is_i32ish(&lhs.ty) || !is_i32ish(&rhs.ty) {
            return Ok(false);
        }
        let Some(opcode) = (if invert {
            invert_i32_cmp(*op).and_then(i32_cmp_opcode)
        } else {
            i32_cmp_opcode(*op)
        }) else {
            return Ok(false);
        };
        self.emit_expr_as(lhs, WasmTy::I32)?;
        self.emit_expr_as(rhs, WasmTy::I32)?;
        self.code.push(opcode);
        Ok(true)
    }

    fn try_i32_bit_identity<'b>(
        &mut self,
        op: BinOp,
        lhs: &'b TypedExpr,
        rhs: &'b TypedExpr,
    ) -> Result<bool, String> {
        if lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
            return Ok(false);
        }
        let (lc, rc) = (int_const(lhs), int_const(rhs));
        let keep = match op {
            BinOp::BitAnd => match (lc, rc) {
                (_, Some(-1)) => Some(lhs),
                (Some(-1), _) => Some(rhs),
                _ => None,
            },
            BinOp::BitOr | BinOp::BitXor => match (lc, rc) {
                (_, Some(0)) => Some(lhs),
                (Some(0), _) => Some(rhs),
                _ => None,
            },
            BinOp::Shl | BinOp::Shr | BinOp::Ushr if rc == Some(0) => Some(lhs),
            _ => None,
        };
        if let Some(expr) = keep {
            self.emit_expr_as(expr, WasmTy::I32)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn try_i32_strength_reduce<'b>(
        &mut self,
        op: BinOp,
        lhs: &'b TypedExpr,
        rhs: &'b TypedExpr,
    ) -> Result<bool, String> {
        if lhs.ty != IrType::I32 || rhs.ty != IrType::I32 {
            return Ok(false);
        }
        let (lc, rc) = (int_const(lhs), int_const(rhs));
        match op {
            BinOp::Add => {
                if rc == Some(0) {
                    self.emit_expr_as(lhs, WasmTy::I32)?;
                    return Ok(true);
                }
                if lc == Some(0) {
                    self.emit_expr_as(rhs, WasmTy::I32)?;
                    return Ok(true);
                }
            }
            BinOp::Sub => {
                if rc == Some(0) {
                    self.emit_expr_as(lhs, WasmTy::I32)?;
                    return Ok(true);
                }
                if let Some(k) = rc
                    && matches!(k, 64 | 8_192 | 1_048_576 | 134_217_728)
                {
                    // For 2^(7n-1), -k needs one fewer SLEB128 byte than k.
                    self.emit_expr_as(lhs, WasmTy::I32)?;
                    self.code.push(0x41);
                    sleb(self.code, i64::from(-k));
                    self.code.push(0x6A);
                    return Ok(true);
                }
            }
            BinOp::Mul => {
                if rc == Some(1) || lc == Some(1) {
                    let keep = if rc == Some(1) { lhs } else { rhs };
                    self.emit_expr_as(keep, WasmTy::I32)?;
                    return Ok(true);
                }
                if rc == Some(0) || lc == Some(0) {
                    let side = if rc == Some(0) { lhs } else { rhs };
                    if !is_pure_expr(side) {
                        self.emit_expr_as(side, WasmTy::I32)?;
                        self.code.push(0x1A);
                    }
                    self.code.extend([0x41, 0x00]);
                    return Ok(true);
                }
                if let Some(k) = rc.and_then(pow2_exp) {
                    self.emit_expr_as(lhs, WasmTy::I32)?;
                    self.code.push(0x41);
                    sleb(self.code, i64::from(k));
                    self.code.push(0x74);
                    return Ok(true);
                }
                if let Some(k) = lc.and_then(pow2_exp) {
                    self.emit_expr_as(rhs, WasmTy::I32)?;
                    self.code.push(0x41);
                    sleb(self.code, i64::from(k));
                    self.code.push(0x74);
                    return Ok(true);
                }
            }
            _ => {}
        }
        Ok(false)
    }

    fn emit_expr_as(&mut self, expr: &TypedExpr, want: WasmTy) -> Result<(), String> {
        let got = self.emit_expr(expr)?;
        match (got, want) {
            (a, b) if a == b => Ok(()),
            (WasmTy::I32, WasmTy::F64) => {
                self.code.push(0xB7); // f64.convert_i32_s
                Ok(())
            }
            (WasmTy::F64, WasmTy::I32) => {
                self.code.extend([0xFC, 0x02]); // i32.trunc_sat_f64_s
                Ok(())
            }
            _ => Err(format!("cannot coerce {got:?} to {want:?}")),
        }
    }

    fn emit_expr(&mut self, expr: &TypedExpr) -> Result<WasmTy, String> {
        match &expr.kind {
            ExprKind::Int(n) => {
                self.code.push(0x41);
                sleb(self.code, i64::from(*n));
                Ok(WasmTy::I32)
            }
            ExprKind::Float(f) => {
                self.code.push(0x44);
                self.code.extend_from_slice(&f.to_le_bytes());
                Ok(WasmTy::F64)
            }
            ExprKind::Bool(b) => {
                self.code.push(0x41);
                sleb(self.code, i64::from(*b));
                Ok(WasmTy::I32)
            }
            ExprKind::Local(slot) => {
                self.emit_local_get(*slot);
                Ok(self.local_types[*slot as usize])
            }
            ExprKind::Bin { op, lhs, rhs } => self.emit_bin(*op, lhs, rhs, &expr.ty),
            ExprKind::Un { op, val } => self.emit_un(*op, val),
            ExprKind::StructNew { shape, fields } => {
                let tid = self.layout.shape_type[shape];
                let sdef = &self.module.shapes[shape.0 as usize];
                for (arg, (_, fty)) in fields.iter().zip(&sdef.fields) {
                    let want = self.layout.wasm_ty(fty, self.module);
                    self.emit_expr_as(arg, want)?;
                }
                self.code.extend([0xFB, 0x00]);
                uleb(self.code, u64::from(tid));
                Ok(WasmTy::StructRef(tid))
            }
            ExprKind::StructGet {
                obj,
                shape,
                field_idx,
            } => {
                let tid = self.layout.shape_type[shape];
                self.emit_expr_as(obj, WasmTy::StructRef(tid))?;
                self.code.extend([0xFB, 0x02]);
                uleb(self.code, u64::from(tid));
                uleb(self.code, u64::from(*field_idx));
                let fty = &self.module.shapes[shape.0 as usize].fields[*field_idx as usize].1;
                Ok(self.layout.wasm_ty(fty, self.module))
            }
            ExprKind::TypedArrayNew { kind, len } => {
                let tid = self.layout.array_type[kind];
                self.emit_expr_as(len, WasmTy::I32)?;
                self.code.extend([0xFB, 0x07]);
                uleb(self.code, u64::from(tid));
                Ok(WasmTy::ArrayRef(tid))
            }
            ExprKind::TypedArrayGet { arr, kind, idx } => {
                let tid = self.layout.array_type[kind];
                self.emit_expr_as(arr, WasmTy::ArrayRef(tid))?;
                self.emit_expr_as(idx, WasmTy::I32)?;
                let op = match kind {
                    TypedArrayKind::Uint8
                    | TypedArrayKind::Uint8Clamped
                    | TypedArrayKind::Uint16 => {
                        0x0D // array.get_u
                    }
                    TypedArrayKind::Int8 | TypedArrayKind::Int16 => 0x0C, // array.get_s
                    _ => 0x0B,                                            // array.get
                };
                self.code.extend([0xFB, op]);
                uleb(self.code, u64::from(tid));
                Ok(match kind {
                    TypedArrayKind::Float32 | TypedArrayKind::Float64 => WasmTy::F64,
                    _ => WasmTy::I32,
                })
            }
            ExprKind::TypedArrayLen { arr, kind } => {
                let tid = self.layout.array_type[kind];
                self.emit_expr_as(arr, WasmTy::ArrayRef(tid))?;
                self.code.extend([0xFB, 0x0F]);
                Ok(WasmTy::I32)
            }
            ExprKind::StrLen(s) => {
                let fidx = self.layout.str_len_fn.ok_or("js-string length missing")?;
                self.emit_expr_as(s, WasmTy::ExternRef)?;
                self.code.push(0x10);
                uleb(self.code, u64::from(fidx));
                Ok(WasmTy::I32)
            }
            ExprKind::StrCharCodeAt { s, idx } => {
                let fidx = self
                    .layout
                    .str_char_code_fn
                    .ok_or("js-string charCodeAt missing")?;
                self.emit_expr_as(s, WasmTy::ExternRef)?;
                self.emit_expr_as(idx, WasmTy::I32)?;
                self.code.push(0x10);
                uleb(self.code, u64::from(fidx));
                Ok(WasmTy::I32)
            }
            ExprKind::CallDirect { callee, args } => {
                let target_fn = &self.module.functions[callee.0 as usize];
                for (arg, (_, pty, _)) in args.iter().zip(&target_fn.params) {
                    let want = self.layout.wasm_ty(pty, self.module);
                    self.emit_expr_as(arg, want)?;
                }
                let fidx = *self
                    .layout
                    .fn_wasm_idx
                    .get(callee)
                    .ok_or("callee not lowered to WasmGC")?;
                self.code.push(0x10);
                uleb(self.code, u64::from(fidx));
                Ok(self.layout.wasm_ty(&target_fn.ret, self.module))
            }
            ExprKind::CallIntrinsic { name, args } => self.emit_intrinsic(name, args),
        }
    }

    fn emit_bin(
        &mut self,
        op: BinOp,
        lhs: &TypedExpr,
        rhs: &TypedExpr,
        out_ty: &IrType,
    ) -> Result<WasmTy, String> {
        let is_bit = matches!(
            op,
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr | BinOp::Ushr
        );
        if is_bit {
            if self.try_i32_bit_identity(op, lhs, rhs)? {
                return Ok(WasmTy::I32);
            }
            if let Some((base, total)) = nested_i32_shift_chain(op, lhs, rhs)
                && let Some(opcode) = i32_shift_opcode(op)
            {
                self.emit_expr_as(base, WasmTy::I32)?;
                self.code.push(0x41);
                sleb(self.code, i64::from(total));
                self.code.push(opcode);
                return Ok(WasmTy::I32);
            }
            self.emit_expr_as(lhs, WasmTy::I32)?;
            self.emit_expr_as(rhs, WasmTy::I32)?;
            self.code.push(match op {
                BinOp::BitAnd => 0x71,
                BinOp::BitOr => 0x72,
                BinOp::BitXor => 0x73,
                BinOp::Shl => 0x74,
                BinOp::Shr => 0x75,
                _ => 0x76,
            });
            return Ok(WasmTy::I32);
        }
        let is_zero_cmp = matches!(
            op,
            BinOp::Eq | BinOp::StrictEq | BinOp::NotEq | BinOp::StrictNotEq
        ) && is_i32ish(&lhs.ty)
            && is_i32ish(&rhs.ty)
            && *out_ty != IrType::F64;
        if is_zero_cmp {
            let keep = if is_zero_const(rhs) {
                Some(lhs)
            } else if is_zero_const(lhs) {
                Some(rhs)
            } else {
                None
            };
            if let Some(expr) = keep {
                let is_eq = matches!(op, BinOp::Eq | BinOp::StrictEq);
                self.emit_expr_as(expr, WasmTy::I32)?;
                self.code.push(0x45);
                if !is_eq {
                    self.code.push(0x45);
                }
                return Ok(WasmTy::I32);
            }
        }
        let use_i32 =
            is_i32ish(&lhs.ty) && is_i32ish(&rhs.ty) && op != BinOp::Div && *out_ty != IrType::F64;
        if use_i32 {
            if self.try_i32_strength_reduce(op, lhs, rhs)? {
                return Ok(WasmTy::I32);
            }
            self.emit_expr_as(lhs, WasmTy::I32)?;
            self.emit_expr_as(rhs, WasmTy::I32)?;
            let opcode = match op {
                BinOp::Add => 0x6A,
                BinOp::Sub => 0x6B,
                BinOp::Mul => 0x6C,
                BinOp::Mod => 0x6F,
                BinOp::Lt => 0x48,
                BinOp::Le => 0x4C,
                BinOp::Gt => 0x4A,
                BinOp::Ge => 0x4E,
                BinOp::Eq | BinOp::StrictEq => 0x46,
                BinOp::NotEq | BinOp::StrictNotEq => 0x47,
                _ => return Err(format!("unsupported i32 op {op:?}")),
            };
            self.code.push(opcode);
            return Ok(WasmTy::I32);
        }
        self.emit_expr_as(lhs, WasmTy::F64)?;
        self.emit_expr_as(rhs, WasmTy::F64)?;
        let (opcode, res) = match op {
            BinOp::Add => (0xA0, WasmTy::F64),
            BinOp::Sub => (0xA1, WasmTy::F64),
            BinOp::Mul => (0xA2, WasmTy::F64),
            BinOp::Div => (0xA3, WasmTy::F64),
            BinOp::Lt => (0x63, WasmTy::I32),
            BinOp::Le => (0x65, WasmTy::I32),
            BinOp::Gt => (0x64, WasmTy::I32),
            BinOp::Ge => (0x66, WasmTy::I32),
            BinOp::Eq | BinOp::StrictEq => (0x61, WasmTy::I32),
            BinOp::NotEq | BinOp::StrictNotEq => (0x62, WasmTy::I32),
            _ => return Err(format!("unsupported f64 op {op:?}")),
        };
        self.code.push(opcode);
        Ok(res)
    }

    fn emit_un(&mut self, op: UnOp, val: &TypedExpr) -> Result<WasmTy, String> {
        match op {
            UnOp::Not => {
                if let ExprKind::Un {
                    op: UnOp::Not,
                    val: inner,
                } = &val.kind
                    && inner.ty == IrType::Bool
                {
                    self.emit_expr_as(inner, WasmTy::I32)?;
                    return Ok(WasmTy::I32);
                }
                if self.try_emit_i32_cmp(val, true)? {
                    return Ok(WasmTy::I32);
                }
                self.emit_expr_as(val, WasmTy::I32)?;
                self.code.push(0x45);
                Ok(WasmTy::I32)
            }
            UnOp::Neg if val.ty == IrType::I32 => {
                self.code.extend([0x41, 0x00]);
                self.emit_expr_as(val, WasmTy::I32)?;
                self.code.push(0x6B);
                Ok(WasmTy::I32)
            }
            UnOp::Neg => {
                self.emit_expr_as(val, WasmTy::F64)?;
                self.code.push(0x9A);
                Ok(WasmTy::F64)
            }
            UnOp::BitNot => {
                self.emit_expr_as(val, WasmTy::I32)?;
                self.code.extend([0x41, 0x7F, 0x73]);
                Ok(WasmTy::I32)
            }
        }
    }

    fn emit_intrinsic(&mut self, name: &str, args: &[TypedExpr]) -> Result<WasmTy, String> {
        match (name, args) {
            ("Math.imul", [a, b]) => {
                self.emit_expr_as(a, WasmTy::I32)?;
                self.emit_expr_as(b, WasmTy::I32)?;
                self.code.push(0x6C);
                Ok(WasmTy::I32)
            }
            ("Math.sqrt", [a]) => {
                self.emit_expr_as(a, WasmTy::F64)?;
                self.code.push(0x9F);
                Ok(WasmTy::F64)
            }
            ("Math.abs", [a]) => {
                self.emit_expr_as(a, WasmTy::F64)?;
                self.code.push(0x99);
                Ok(WasmTy::F64)
            }
            ("Math.floor", [a]) => {
                self.emit_expr_as(a, WasmTy::F64)?;
                self.code.push(0x9C);
                Ok(WasmTy::F64)
            }
            ("Math.ceil", [a]) => {
                self.emit_expr_as(a, WasmTy::F64)?;
                self.code.push(0x9B);
                Ok(WasmTy::F64)
            }
            ("Math.trunc", [a]) => {
                self.emit_expr_as(a, WasmTy::F64)?;
                self.code.push(0x9E);
                Ok(WasmTy::F64)
            }
            ("Math.round", [a]) => {
                self.emit_expr_as(a, WasmTy::F64)?;
                self.code.push(0x9D);
                Ok(WasmTy::F64)
            }
            ("Math.min", [a, b]) => {
                self.emit_expr_as(a, WasmTy::F64)?;
                self.emit_expr_as(b, WasmTy::F64)?;
                self.code.push(0xA4);
                Ok(WasmTy::F64)
            }
            ("Math.max", [a, b]) => {
                self.emit_expr_as(a, WasmTy::F64)?;
                self.emit_expr_as(b, WasmTy::F64)?;
                self.code.push(0xA5);
                Ok(WasmTy::F64)
            }
            _ => Err(format!("unsupported WasmGC intrinsic {name}")),
        }
    }

    fn emit_default(&mut self, ty: WasmTy) {
        match ty {
            WasmTy::I32 => self.code.extend([0x41, 0x00]),
            WasmTy::F64 => {
                self.code.push(0x44);
                self.code.extend_from_slice(&0.0f64.to_le_bytes());
            }
            WasmTy::ExternRef => self.code.extend([0xD0, VAL_EXTERNREF]),
            WasmTy::StructRef(tid) | WasmTy::ArrayRef(tid) => {
                self.code.push(0xD0);
                sleb(self.code, i64::from(tid));
            }
        }
    }
}

fn int_const(expr: &TypedExpr) -> Option<i32> {
    match &expr.kind {
        ExprKind::Int(n) if expr.ty == IrType::I32 => Some(*n),
        _ => None,
    }
}

fn i32_shift_opcode(op: BinOp) -> Option<u8> {
    Some(match op {
        BinOp::Shl => 0x74,
        BinOp::Shr => 0x75,
        BinOp::Ushr => 0x76,
        _ => return None,
    })
}

/// Folds a nested same-op I32 shift chain while the summed count stays below 32.
fn nested_i32_shift_chain<'a>(
    op: BinOp,
    lhs: &'a TypedExpr,
    rhs: &TypedExpr,
) -> Option<(&'a TypedExpr, u32)> {
    if lhs.ty != IrType::I32 || rhs.ty != IrType::I32 || i32_shift_opcode(op).is_none() {
        return None;
    }
    let k2 = int_const(rhs)?;
    if !(0..32).contains(&k2) {
        return None;
    }
    let mut base = lhs;
    let mut total = k2 as u32;
    while let ExprKind::Bin {
        op: inner_op,
        lhs: inner_lhs,
        rhs: inner_rhs,
    } = &base.kind
    {
        if *inner_op != op || inner_lhs.ty != IrType::I32 || inner_rhs.ty != IrType::I32 {
            break;
        }
        let Some(k1) = int_const(inner_rhs) else {
            break;
        };
        if !(0..32).contains(&k1) || total + k1 as u32 >= 32 {
            break;
        }
        total += k1 as u32;
        base = inner_lhs;
    }
    (base != lhs).then_some((base, total))
}

fn pow2_exp(n: i32) -> Option<u32> {
    (n > 1 && (n & (n - 1)) == 0).then(|| n.trailing_zeros())
}

fn is_pure_expr(expr: &TypedExpr) -> bool {
    match &expr.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Local(_) => true,
        ExprKind::Un { val, .. } => is_pure_expr(val),
        ExprKind::Bin { op, lhs, rhs } => {
            !matches!(op, BinOp::Div | BinOp::Mod) && is_pure_expr(lhs) && is_pure_expr(rhs)
        }
        _ => false,
    }
}

fn i32_cmp_opcode(op: BinOp) -> Option<u8> {
    Some(match op {
        BinOp::Lt => 0x48,
        BinOp::Gt => 0x4A,
        BinOp::Le => 0x4C,
        BinOp::Ge => 0x4E,
        BinOp::Eq | BinOp::StrictEq => 0x46,
        BinOp::NotEq | BinOp::StrictNotEq => 0x47,
        _ => return None,
    })
}

fn invert_i32_cmp(op: BinOp) -> Option<BinOp> {
    Some(match op {
        BinOp::Lt => BinOp::Ge,
        BinOp::Le => BinOp::Gt,
        BinOp::Gt => BinOp::Le,
        BinOp::Ge => BinOp::Lt,
        BinOp::Eq | BinOp::StrictEq => BinOp::NotEq,
        BinOp::NotEq | BinOp::StrictNotEq => BinOp::Eq,
        _ => return None,
    })
}

fn is_i32ish(ty: &IrType) -> bool {
    matches!(ty, IrType::I32 | IrType::Bool)
}

/// True when `expr` emits a constant zero as `i32.const 0`.
fn is_zero_const(expr: &TypedExpr) -> bool {
    match &expr.kind {
        ExprKind::Int(0) => expr.ty == IrType::I32,
        ExprKind::Bool(false) => true,
        _ => false,
    }
}

/// Matches `x == 0` / `x != 0` on i32/bool operands; f64 stays out for NaN semantics.
fn i32_zero_cmp(expr: &TypedExpr) -> Option<(BinOp, &TypedExpr)> {
    if expr.ty == IrType::F64 {
        return None;
    }
    let ExprKind::Bin { op, lhs, rhs } = &expr.kind else {
        return None;
    };
    if !matches!(
        op,
        BinOp::Eq | BinOp::StrictEq | BinOp::NotEq | BinOp::StrictNotEq
    ) {
        return None;
    }
    if is_i32ish(&lhs.ty) && is_zero_const(rhs) {
        return Some((*op, lhs));
    }
    if is_i32ish(&rhs.ty) && is_zero_const(lhs) {
        return Some((*op, rhs));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustc_hash::FxHashMap;
    use ts_aot_ir::{AotReport, HirContext, Tier, TypedBody, lower_body, read_custom_section};

    fn local(slot: u32, ty: IrType) -> TypedExpr {
        TypedExpr {
            ty,
            kind: ExprKind::Local(slot),
        }
    }

    fn int_const_expr(n: i32) -> TypedExpr {
        TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Int(n),
        }
    }

    fn float_const_expr(v: f64) -> TypedExpr {
        TypedExpr {
            ty: IrType::F64,
            kind: ExprKind::Float(v),
        }
    }

    fn bin(op: BinOp, lhs: TypedExpr, rhs: TypedExpr, ty: IrType) -> TypedExpr {
        TypedExpr {
            ty,
            kind: ExprKind::Bin {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
        }
    }

    fn not(val: TypedExpr) -> TypedExpr {
        TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Un {
                op: UnOp::Not,
                val: Box::new(val),
            },
        }
    }

    fn emit_typed_body(params: Vec<(String, IrType)>, ret: IrType, body: TypedBody) -> Vec<u8> {
        let params = params
            .into_iter()
            .map(|(name, ty)| (name, ty, Tier::Tier1Proven))
            .collect();
        let mut fn_by_name = FxHashMap::default();
        fn_by_name.insert("testFn".to_owned(), FnId(0));
        let f = FnIr {
            id: FnId(0),
            name: "testFn".to_owned(),
            exported: true,
            params,
            ret,
            blocks: Vec::new(),
            typed_body: Some(body),
            locals: FxHashMap::default(),
            has_unsafe_boundary: false,
            calls_to: Vec::new(),
        };
        let module = ModuleIr {
            file: "test.ts".to_owned(),
            js_source: String::new(),
            shapes: Vec::new(),
            shape_by_name: FxHashMap::default(),
            functions: vec![f],
            fn_by_name,
            report: AotReport::default(),
        };
        let compiled: Vec<&FnIr> = module
            .functions
            .iter()
            .filter(|f| f.typed_body.is_some())
            .collect();
        let layout = TypeLayout::new(&module, &compiled);
        emit_fn_body(&module, &module.functions[0], &layout).expect("emit test fn")
    }

    fn emit_test_fn(
        params: Vec<(&str, IrType)>,
        ret: IrType,
        locals: Vec<IrType>,
        stmts: Vec<TypedStmt>,
    ) -> Vec<u8> {
        let params = params
            .into_iter()
            .map(|(name, ty)| (name.to_owned(), ty))
            .collect();
        emit_typed_body(params, ret, TypedBody { locals, stmts })
    }

    fn emit_lowered_body(src: &str, params: &[(&str, IrType)], ret: IrType) -> Vec<u8> {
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
            .map(|(name, ty)| ((*name).to_owned(), ty.clone()))
            .collect();
        let body = lower_body(src, &owned, &ctx).expect("lower body");
        emit_typed_body(owned, ret, body)
    }

    fn emit_named_fn_body(ts: &str, name: &str) -> Vec<u8> {
        let module = compile_to_ir("pick.ts", ts, None);
        let compiled: Vec<&FnIr> = module
            .functions
            .iter()
            .filter(|f| f.typed_body.is_some())
            .collect();
        let layout = TypeLayout::new(&module, &compiled);
        let f = module
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("missing function {name}"));
        emit_fn_body(&module, f, &layout).expect("emit named fn")
    }

    #[test]
    fn patches_local_set_get_to_local_tee() {
        let body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32, IrType::I32],
            vec![
                TypedStmt::Let {
                    slot: 1,
                    ty: IrType::I32,
                    init: bin(
                        BinOp::Add,
                        local(0, IrType::I32),
                        int_const_expr(1),
                        IrType::I32,
                    ),
                },
                TypedStmt::Return(Some(local(1, IrType::I32))),
            ],
        );
        assert!(
            body.windows(2).any(|w| w == [0x22, 0x01]),
            "expected local.tee: {body:?}"
        );
        assert!(
            !body.windows(2).any(|w| w == [0x21, 0x01]),
            "local.set must be patched: {body:?}"
        );
        assert!(
            !body.windows(2).any(|w| w == [0x20, 0x01]),
            "local.get must be elided: {body:?}"
        );
    }

    #[test]
    fn keeps_local_set_when_other_code_intervenes() {
        let body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32, IrType::I32],
            vec![
                TypedStmt::Let {
                    slot: 1,
                    ty: IrType::I32,
                    init: bin(
                        BinOp::Add,
                        local(0, IrType::I32),
                        int_const_expr(1),
                        IrType::I32,
                    ),
                },
                TypedStmt::Return(Some(bin(
                    BinOp::Add,
                    int_const_expr(2),
                    local(1, IrType::I32),
                    IrType::I32,
                ))),
            ],
        );
        assert!(body.windows(2).any(|w| w == [0x21, 0x01]));
        assert!(body.windows(2).any(|w| w == [0x20, 0x01]));
        assert!(!body.windows(2).any(|w| w == [0x22, 0x01]));
    }

    #[test]
    fn strength_reduces_i32_mul_constants() {
        let body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bin(
                BinOp::Mul,
                local(0, IrType::I32),
                int_const_expr(8),
                IrType::I32,
            )))],
        );
        assert!(
            body.windows(3).any(|w| w == [0x41, 0x03, 0x74]),
            "expected i32.shl 3: {body:?}"
        );
        assert!(!body.contains(&0x6C), "i32.mul must be removed: {body:?}");

        let zero = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bin(
                BinOp::Mul,
                local(0, IrType::I32),
                int_const_expr(0),
                IrType::I32,
            )))],
        );
        assert!(!zero.windows(2).any(|w| w == [0x20, 0x00]));
        assert!(!zero.contains(&0x6C));
        assert!(zero.windows(2).any(|w| w == [0x41, 0x00]));

        let one = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bin(
                BinOp::Mul,
                local(0, IrType::I32),
                int_const_expr(1),
                IrType::I32,
            )))],
        );
        assert!(one.windows(2).any(|w| w == [0x20, 0x00]));
        assert!(!one.contains(&0x6C));
    }

    #[test]
    fn lowered_i32_nested_pow2_mul_emits_single_shl_and_keeps_non_pow2_mul() {
        let shifted = emit_lowered_body("return (x * 4) * 8;", &[("x", IrType::I32)], IrType::I32);
        assert!(
            shifted.windows(3).any(|w| w == [0x41, 0x05, 0x74]),
            "expected i32.const 5; i32.shl: {shifted:?}"
        );
        assert!(
            !shifted.contains(&0x6C),
            "i32.mul must be removed: {shifted:?}"
        );
        assert_eq!(
            shifted.iter().filter(|&&b| b == 0x74).count(),
            1,
            "expected one i32.shl for nested pow2 mul: {shifted:?}"
        );

        let kept = emit_lowered_body("return x * 6;", &[("x", IrType::I32)], IrType::I32);
        assert!(
            kept.windows(3).any(|w| w == [0x41, 0x06, 0x6C]),
            "expected i32.const 6; i32.mul: {kept:?}"
        );
        assert!(
            !kept.contains(&0x74),
            "x * 6 must not emit i32.shl: {kept:?}"
        );
    }

    #[test]
    fn keeps_side_effects_when_folding_i32_mul_zero() {
        let side = bin(
            BinOp::Div,
            local(0, IrType::I32),
            int_const_expr(1),
            IrType::I32,
        );
        let body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bin(
                BinOp::Mul,
                side,
                int_const_expr(0),
                IrType::I32,
            )))],
        );
        assert!(body.contains(&0xA3), "side expression must run: {body:?}");
        assert!(
            body.contains(&0x1A),
            "side result must be dropped: {body:?}"
        );
        assert!(!body.contains(&0x6C), "i32.mul must be removed: {body:?}");
    }

    #[test]
    fn fuses_i32_compare_branch_inversion() {
        let cond = bin(
            BinOp::Lt,
            local(0, IrType::I32),
            int_const_expr(10),
            IrType::Bool,
        );
        let while_body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::While {
                cond,
                body: Vec::new(),
            }],
        );
        assert!(
            while_body
                .windows(5)
                .any(|w| w == [0x41, 0x0A, 0x4E, 0x0D, 0x01]),
            "expected fused i32.ge_s + br_if: {while_body:?}"
        );
        assert!(
            !while_body.contains(&0x45),
            "while exit emitted eqz: {while_body:?}"
        );

        let cmp = bin(
            BinOp::Lt,
            local(0, IrType::I32),
            int_const_expr(10),
            IrType::Bool,
        );
        let not_cond = TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Un {
                op: UnOp::Not,
                val: Box::new(cmp),
            },
        };
        let if_body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::If {
                cond: not_cond,
                then_body: Vec::new(),
                else_body: Vec::new(),
            }],
        );
        assert!(
            if_body.windows(3).any(|w| w == [0x41, 0x0A, 0x4E]),
            "expected fused i32.ge_s for !(x < 10): {if_body:?}"
        );
        assert!(
            !if_body.contains(&0x45),
            "negated if emitted eqz: {if_body:?}"
        );
    }

    #[test]
    fn fuses_all_i32_order_branch_inversions_and_keeps_f64_eqz() {
        for (op, fwd, inv) in [
            (BinOp::Lt, 0x48u8, 0x4Eu8),
            (BinOp::Le, 0x4Cu8, 0x4Au8),
            (BinOp::Gt, 0x4Au8, 0x4Cu8),
            (BinOp::Ge, 0x4Eu8, 0x48u8),
        ] {
            let body = emit_test_fn(
                vec![("n", IrType::I32)],
                IrType::Undef,
                vec![IrType::I32],
                vec![TypedStmt::While {
                    cond: bin(op, local(0, IrType::I32), int_const_expr(10), IrType::Bool),
                    body: Vec::new(),
                }],
            );
            assert!(
                body.windows(3).any(|w| w == [0x41, 0x0A, inv]),
                "expected inverted {op:?} opcode {inv:#x}: {body:?}"
            );
            assert!(
                !body.contains(&0x45),
                "inverted {op:?} emitted i32.eqz: {body:?}"
            );
            assert!(
                !body.contains(&fwd),
                "forward {op:?} opcode {fwd:#x} leaked: {body:?}"
            );
        }
        for (op, f64_op) in [
            (BinOp::Lt, 0x63u8),
            (BinOp::Le, 0x65u8),
            (BinOp::Gt, 0x64u8),
            (BinOp::Ge, 0x66u8),
        ] {
            let body = emit_test_fn(
                vec![("x", IrType::F64)],
                IrType::Undef,
                vec![IrType::F64],
                vec![TypedStmt::While {
                    cond: bin(
                        op,
                        local(0, IrType::F64),
                        float_const_expr(10.0),
                        IrType::Bool,
                    ),
                    body: Vec::new(),
                }],
            );
            assert!(
                body.contains(&f64_op),
                "expected f64 {op:?} opcode {f64_op:#x}: {body:?}"
            );
            assert!(
                body.contains(&0x45),
                "f64 {op:?} must keep i32.eqz for NaN: {body:?}"
            );
            for i32_op in [0x48u8, 0x4A, 0x4C, 0x4E] {
                assert!(
                    !body.contains(&i32_op),
                    "f64 {op:?} emitted i32 order opcode {i32_op:#x}: {body:?}"
                );
            }
        }
    }

    #[test]
    fn keeps_f64_compare_nan_semantics() {
        let while_cond = bin(
            BinOp::Lt,
            local(0, IrType::F64),
            float_const_expr(10.0),
            IrType::Bool,
        );
        let while_body = emit_test_fn(
            vec![("x", IrType::F64)],
            IrType::Undef,
            vec![IrType::F64],
            vec![TypedStmt::While {
                cond: while_cond,
                body: Vec::new(),
            }],
        );
        assert!(
            while_body.contains(&0x63),
            "expected f64.lt: {while_body:?}"
        );
        assert!(
            while_body.contains(&0x45),
            "expected i32.eqz: {while_body:?}"
        );
        assert!(
            !while_body.contains(&0x66),
            "must not emit f64.ge: {while_body:?}"
        );

        let cmp = bin(
            BinOp::Lt,
            local(0, IrType::F64),
            float_const_expr(10.0),
            IrType::Bool,
        );
        let if_cond = TypedExpr {
            ty: IrType::Bool,
            kind: ExprKind::Un {
                op: UnOp::Not,
                val: Box::new(cmp),
            },
        };
        let if_body = emit_test_fn(
            vec![("x", IrType::F64)],
            IrType::Undef,
            vec![IrType::F64],
            vec![TypedStmt::If {
                cond: if_cond,
                then_body: Vec::new(),
                else_body: Vec::new(),
            }],
        );
        assert!(if_body.contains(&0x63), "expected f64.lt: {if_body:?}");
        assert!(if_body.contains(&0x45), "expected i32.eqz: {if_body:?}");
        assert!(
            !if_body.contains(&0x66),
            "must not emit f64.ge: {if_body:?}"
        );
    }

    #[test]
    fn lowered_not_i32_cmp_drops_eqz_but_f64_keeps_it() {
        let i32_body = emit_lowered_body(
            "return !(a < b);",
            &[("a", IrType::I32), ("b", IrType::I32)],
            IrType::Bool,
        );
        assert!(
            i32_body.windows(3).any(|w| w == [0x20, 0x01, 0x4E]),
            "expected i32.ge_s for lowered !(a < b): {i32_body:?}"
        );
        assert!(
            !i32_body.contains(&0x45),
            "lowered !(a < b) emitted i32.eqz: {i32_body:?}"
        );

        let f64_body = emit_lowered_body(
            "return !(x < y);",
            &[("x", IrType::F64), ("y", IrType::F64)],
            IrType::Bool,
        );
        assert!(
            f64_body.windows(3).any(|w| w == [0x20, 0x01, 0x63]),
            "expected f64.lt for lowered !(x < y): {f64_body:?}"
        );
        assert!(
            f64_body.contains(&0x45),
            "lowered !(x < y) on F64 must keep i32.eqz: {f64_body:?}"
        );
        assert!(
            !f64_body.contains(&0x66),
            "F64 !(x < y) must not emit f64.ge: {f64_body:?}"
        );
    }

    #[test]
    fn lowers_i32_eq_zero_to_eqz() {
        let lhs_eq = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bin(
                BinOp::Eq,
                local(0, IrType::I32),
                int_const_expr(0),
                IrType::Bool,
            )))],
        );
        assert!(
            lhs_eq.windows(3).any(|w| w == [0x20, 0x00, 0x45]),
            "expected local.get + i32.eqz: {lhs_eq:?}"
        );
        assert!(
            !lhs_eq.contains(&0x46),
            "i32.eq must be removed: {lhs_eq:?}"
        );

        let rhs_eq = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bin(
                BinOp::StrictEq,
                int_const_expr(0),
                local(0, IrType::I32),
                IrType::Bool,
            )))],
        );
        assert!(
            rhs_eq.windows(3).any(|w| w == [0x20, 0x00, 0x45]),
            "expected local.get + i32.eqz: {rhs_eq:?}"
        );
        assert!(
            !rhs_eq.contains(&0x46),
            "i32.eq must be removed: {rhs_eq:?}"
        );

        for (op, swapped) in [
            (BinOp::StrictNotEq, false),
            (BinOp::StrictNotEq, true),
            (BinOp::NotEq, false),
            (BinOp::NotEq, true),
        ] {
            let (lhs, rhs) = if swapped {
                (int_const_expr(0), local(0, IrType::I32))
            } else {
                (local(0, IrType::I32), int_const_expr(0))
            };
            let ne = emit_test_fn(
                vec![("n", IrType::I32)],
                IrType::I32,
                vec![IrType::I32],
                vec![TypedStmt::Return(Some(bin(op, lhs, rhs, IrType::Bool)))],
            );
            assert!(
                ne.windows(4).any(|w| w == [0x20, 0x00, 0x45, 0x45]),
                "expected double eqz for {op:?}: {ne:?}"
            );
            assert!(!ne.contains(&0x41), "no i32.const 0: {ne:?}");
            assert!(!ne.contains(&0x47), "i32.ne must be removed: {ne:?}");
        }
    }

    #[test]
    fn fuses_i32_zero_comparison_branch_conditions() {
        let while_ne = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::While {
                cond: bin(
                    BinOp::NotEq,
                    local(0, IrType::I32),
                    int_const_expr(0),
                    IrType::Bool,
                ),
                body: Vec::new(),
            }],
        );
        assert!(
            while_ne
                .windows(5)
                .any(|w| w == [0x20, 0x00, 0x45, 0x0D, 0x01]),
            "expected x; i32.eqz; br_if: {while_ne:?}"
        );
        assert!(!while_ne.contains(&0x41), "no i32.const 0: {while_ne:?}");
        assert!(
            !while_ne.contains(&0x47),
            "i32.ne must be dropped: {while_ne:?}"
        );

        let while_eq = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::While {
                cond: bin(
                    BinOp::Eq,
                    local(0, IrType::I32),
                    int_const_expr(0),
                    IrType::Bool,
                ),
                body: Vec::new(),
            }],
        );
        assert!(
            while_eq.windows(4).any(|w| w == [0x20, 0x00, 0x0D, 0x01]),
            "expected direct x; br_if: {while_eq:?}"
        );
        assert!(
            !while_eq.contains(&0x45),
            "eqz must be elided: {while_eq:?}"
        );
        assert!(
            !while_eq.contains(&0x46),
            "i32.eq must be dropped: {while_eq:?}"
        );
        assert!(!while_eq.contains(&0x41), "no i32.const 0: {while_eq:?}");

        let if_ne = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::If {
                cond: bin(
                    BinOp::NotEq,
                    local(0, IrType::I32),
                    int_const_expr(0),
                    IrType::Bool,
                ),
                then_body: Vec::new(),
                else_body: Vec::new(),
            }],
        );
        assert!(
            if_ne
                .windows(4)
                .any(|w| w == [0x20, 0x00, 0x04, BLOCK_VOID]),
            "expected direct x; if: {if_ne:?}"
        );
        assert!(!if_ne.contains(&0x41), "no i32.const 0: {if_ne:?}");
        assert!(!if_ne.contains(&0x47), "i32.ne must be dropped: {if_ne:?}");
        assert!(!if_ne.contains(&0x45), "eqz must be elided: {if_ne:?}");

        let if_eq = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::If {
                cond: bin(
                    BinOp::Eq,
                    local(0, IrType::I32),
                    int_const_expr(0),
                    IrType::Bool,
                ),
                then_body: Vec::new(),
                else_body: Vec::new(),
            }],
        );
        assert!(
            if_eq
                .windows(5)
                .any(|w| w == [0x20, 0x00, 0x45, 0x04, BLOCK_VOID]),
            "expected x; i32.eqz; if: {if_eq:?}"
        );
        assert!(!if_eq.contains(&0x46), "i32.eq must be dropped: {if_eq:?}");
        assert!(!if_eq.contains(&0x41), "no i32.const 0: {if_eq:?}");
    }

    #[test]
    fn fuses_i32_left_zero_comparison_branch_conditions() {
        let while_eq = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::While {
                cond: bin(
                    BinOp::StrictEq,
                    int_const_expr(0),
                    local(0, IrType::I32),
                    IrType::Bool,
                ),
                body: Vec::new(),
            }],
        );
        assert!(
            while_eq.windows(4).any(|w| w == [0x20, 0x00, 0x0D, 0x01]),
            "expected direct x; br_if: {while_eq:?}"
        );
        assert!(!while_eq.contains(&0x41), "no i32.const 0: {while_eq:?}");
        assert!(
            !while_eq.contains(&0x45),
            "eqz must be elided: {while_eq:?}"
        );
        assert!(
            !while_eq.contains(&0x46),
            "i32.eq must be dropped: {while_eq:?}"
        );

        let while_ne = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::While {
                cond: bin(
                    BinOp::StrictNotEq,
                    int_const_expr(0),
                    local(0, IrType::I32),
                    IrType::Bool,
                ),
                body: Vec::new(),
            }],
        );
        assert!(
            while_ne
                .windows(5)
                .any(|w| w == [0x20, 0x00, 0x45, 0x0D, 0x01]),
            "expected x; i32.eqz; br_if: {while_ne:?}"
        );
        assert!(!while_ne.contains(&0x41), "no i32.const 0: {while_ne:?}");
        assert!(
            !while_ne.contains(&0x47),
            "i32.ne must be dropped: {while_ne:?}"
        );

        let if_eq = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::If {
                cond: bin(
                    BinOp::StrictEq,
                    int_const_expr(0),
                    local(0, IrType::I32),
                    IrType::Bool,
                ),
                then_body: Vec::new(),
                else_body: Vec::new(),
            }],
        );
        assert!(
            if_eq
                .windows(5)
                .any(|w| w == [0x20, 0x00, 0x45, 0x04, BLOCK_VOID]),
            "expected x; i32.eqz; if: {if_eq:?}"
        );
        assert!(!if_eq.contains(&0x41), "no i32.const 0: {if_eq:?}");
        assert!(!if_eq.contains(&0x46), "i32.eq must be dropped: {if_eq:?}");

        let if_ne = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::If {
                cond: bin(
                    BinOp::StrictNotEq,
                    int_const_expr(0),
                    local(0, IrType::I32),
                    IrType::Bool,
                ),
                then_body: Vec::new(),
                else_body: Vec::new(),
            }],
        );
        assert!(
            if_ne
                .windows(4)
                .any(|w| w == [0x20, 0x00, 0x04, BLOCK_VOID]),
            "expected direct x; if: {if_ne:?}"
        );
        assert!(!if_ne.contains(&0x41), "no i32.const 0: {if_ne:?}");
        assert!(!if_ne.contains(&0x45), "eqz must be elided: {if_ne:?}");
        assert!(!if_ne.contains(&0x47), "i32.ne must be dropped: {if_ne:?}");
    }

    #[test]
    fn keeps_f64_ne_zero_nan_semantics() {
        let while_ne = emit_test_fn(
            vec![("x", IrType::F64)],
            IrType::Undef,
            vec![IrType::F64],
            vec![TypedStmt::While {
                cond: bin(
                    BinOp::NotEq,
                    local(0, IrType::F64),
                    float_const_expr(0.0),
                    IrType::Bool,
                ),
                body: Vec::new(),
            }],
        );
        assert!(while_ne.contains(&0x44), "expected f64.const: {while_ne:?}");
        assert!(while_ne.contains(&0x62), "expected f64.ne: {while_ne:?}");
        assert!(
            while_ne.windows(2).any(|w| w == [0x62, 0x45]),
            "expected f64.ne + eqz: {while_ne:?}"
        );
        assert!(
            !while_ne.windows(4).any(|w| w == [0x20, 0x00, 0x0D, 0x01]),
            "f64 must not be branch-fused: {while_ne:?}"
        );
    }

    #[test]
    fn emits_wasmgc_for_structs_typed_arrays_and_js_strings() {
        let ts = r#"
interface Vec2 {
  x: number;
  y: number;
}
function dotSum(n: number): number {
  let acc: number = 0.0;
  for (let i: number = 0; i < n; i++) {
    const a: Vec2 = { x: i * 0.5, y: i * 1.5 };
    const b: Vec2 = { x: 2.0, y: 3.0 };
    acc = acc + (a.x * b.x + a.y * b.y);
  }
  return Math.round(acc);
}
function sieveCount(limit: number): number {
  const flags = new Int32Array(limit);
  let count: number = 0;
  for (let i: number = 2; i < limit; i++) {
    if (flags[i] === 0) {
      count = count + 1;
      let j: number = i + i;
      while (j < limit) {
        flags[j] = 1;
        j = j + i;
      }
    }
  }
  return count;
}
function hashAscii(s: string): number {
  const n: number = s.length;
  let h: number = 216613626;
  for (let i: number = 0; i < n; i++) {
    h = (Math.imul(h, 31) + s.charCodeAt(i)) | 0;
  }
  return h;
}
"#;
        let art = compile_ts_wasmgc("demo.ts", ts).expect("compile WasmGC");
        assert_eq!(WasmGcBackend.name(), "wasmgc-v1");
        assert!(art.uses_js_strings);
        assert_eq!(art.struct_count, 1);
        assert_eq!(art.exported_fns, vec!["dotSum", "sieveCount", "hashAscii"]);
        assert_eq!(
            read_custom_section(&art.wasm, KS_WASMGC_ABI_SECTION),
            Some(&[1u8][..])
        );
    }

    #[test]
    fn auto_vectorizes_mandelbrot_kernel_to_f64x2_simd128() {
        let ts = r#"
function mandelbrotEscape(cx: number, cy: number, maxIter: number): number {
  const limit: number = maxIter | 0;
  let zr: number = 0.0;
  let zi: number = 0.0;
  let zr2: number = 0.0;
  let zi2: number = 0.0;
  let iter: number = 0;
  while (iter < limit && zr2 + zi2 <= 256.0) {
    zi = 2.0 * zr * zi + cy;
    zr = zr2 - zi2 + cx;
    zr2 = zr * zr;
    zi2 = zi * zi;
    iter = iter + 1;
  }
  if (iter >= limit) {
    return -1.0;
  }
  const m1: number = Math.sqrt(zr2 + zi2);
  const m2: number = Math.sqrt(m1);
  const m3: number = Math.sqrt(m2);
  const nu: number = 1.0 - (m3 - 2.0) * 0.5;
  return iter + nu;
}
"#;
        let art = compile_ts_wasmgc("mandelbrot.ts", ts).expect("compile SIMD WasmGC");
        assert!(
            art.exported_fns
                .iter()
                .any(|f| f == "mandelbrotRenderFrameSimd")
        );
        assert!(art.wasm.windows(2).any(|w| w == [0xFD, 0x0B]));
    }

    #[test]
    fn deduplicates_identical_function_types() {
        let mk = |id: u32, name: &str| FnIr {
            id: FnId(id),
            name: name.to_owned(),
            exported: true,
            params: vec![("x".to_owned(), IrType::F64, Tier::Tier1Proven)],
            ret: IrType::F64,
            blocks: Vec::new(),
            typed_body: Some(TypedBody {
                locals: vec![IrType::F64],
                stmts: Vec::new(),
            }),
            locals: FxHashMap::default(),
            has_unsafe_boundary: false,
            calls_to: Vec::new(),
        };
        let module = ModuleIr {
            file: "dedup.ts".to_owned(),
            js_source: String::new(),
            shapes: Vec::new(),
            shape_by_name: FxHashMap::default(),
            functions: vec![mk(0, "a"), mk(1, "b")],
            fn_by_name: FxHashMap::default(),
            report: AotReport::default(),
        };
        let compiled: Vec<&FnIr> = module.functions.iter().collect();
        let layout = TypeLayout::new(&module, &compiled);
        assert_eq!(layout.fn_type[&FnId(0)], layout.fn_type[&FnId(1)]);
        let func_types = layout
            .type_entries
            .iter()
            .filter(|e| e.first() == Some(&TYPE_FUNC))
            .count();
        assert_eq!(func_types, 1);
    }

    #[test]
    fn run_length_encodes_and_omits_unused_locals() {
        let body = emit_test_fn(
            vec![("n", IrType::F64)],
            IrType::I32,
            vec![
                IrType::F64,
                IrType::F64,
                IrType::I32,
                IrType::F64,
                IrType::I32,
            ],
            vec![
                TypedStmt::Let {
                    slot: 1,
                    ty: IrType::F64,
                    init: float_const_expr(1.0),
                },
                TypedStmt::Let {
                    slot: 3,
                    ty: IrType::F64,
                    init: float_const_expr(2.0),
                },
                TypedStmt::Assign {
                    slot: 4,
                    val: int_const_expr(7),
                },
                TypedStmt::Return(Some(local(4, IrType::I32))),
            ],
        );
        assert_eq!(&body[..5], &[2, 1, VAL_I32, 2, VAL_F64][..]);
        assert!(
            body.windows(2).any(|w| w == [0x21, 0x03]),
            "slot 3 must be remapped to local 3: {body:?}"
        );
        assert!(
            body.windows(2).any(|w| w == [0x22, 0x01]),
            "slot 4 must be remapped to local 1: {body:?}"
        );
        assert!(
            !body
                .windows(2)
                .any(|w| matches!(w[0], 0x20 | 0x21 | 0x22) && w[1] == 4),
            "unused slot 2 must not be declared or addressed: {body:?}"
        );
    }

    #[test]
    fn collapses_return_if_and_drops_dead_local_set() {
        let cond = bin(
            BinOp::Ge,
            local(0, IrType::I32),
            int_const_expr(1),
            IrType::Bool,
        );
        let body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32, IrType::I32],
            vec![
                TypedStmt::Let {
                    slot: 1,
                    ty: IrType::I32,
                    init: int_const_expr(7),
                },
                TypedStmt::If {
                    cond,
                    then_body: vec![TypedStmt::Return(Some(int_const_expr(10)))],
                    else_body: vec![TypedStmt::Return(Some(int_const_expr(20)))],
                },
            ],
        );
        assert!(body.windows(2).any(|w| w == [0x04, VAL_I32]));
        assert!(!body.windows(2).any(|w| w == [0x04, BLOCK_VOID]));
        assert!(body.windows(2).any(|w| w == [0x0B, 0x0F]));
        assert!(!body.windows(2).any(|w| w == [0x41, 0x00]));
        assert_eq!(body.iter().filter(|&byte| *byte == 0x0F).count(), 1);

        let drop_body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32, IrType::I32],
            vec![
                TypedStmt::Let {
                    slot: 1,
                    ty: IrType::I32,
                    init: bin(
                        BinOp::Add,
                        local(0, IrType::I32),
                        int_const_expr(1),
                        IrType::I32,
                    ),
                },
                TypedStmt::Return(Some(local(0, IrType::I32))),
            ],
        );
        assert!(!drop_body.windows(2).any(|w| w == [0x21, 0x01]));
        assert!(drop_body.contains(&0x1A));
    }

    #[test]
    fn folds_i32_sub_boundary_constant_to_add() {
        let body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bin(
                BinOp::Sub,
                local(0, IrType::I32),
                int_const_expr(64),
                IrType::I32,
            )))],
        );
        assert!(body.windows(3).any(|w| w == [0x41, 0x40, 0x6A]));
        assert!(!body.contains(&0x6B));

        let plain = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bin(
                BinOp::Sub,
                local(0, IrType::I32),
                int_const_expr(65),
                IrType::I32,
            )))],
        );
        assert!(plain.contains(&0x6B));
    }

    #[test]
    fn compares_bool_locals_with_i32_ops_not_f64() {
        let body = emit_test_fn(
            vec![("a", IrType::Bool), ("b", IrType::Bool)],
            IrType::Bool,
            vec![IrType::Bool, IrType::Bool],
            vec![TypedStmt::Return(Some(bin(
                BinOp::StrictEq,
                local(0, IrType::Bool),
                local(1, IrType::Bool),
                IrType::Bool,
            )))],
        );
        assert!(body.contains(&0x46), "expected i32.eq: {body:?}");
        assert!(!body.contains(&0x44), "no f64.const: {body:?}");
        assert!(!body.contains(&0xB7), "no convert: {body:?}");
    }

    #[test]
    fn omits_empty_else_byte_in_if_statements() {
        let cond = bin(
            BinOp::Ge,
            local(0, IrType::I32),
            int_const_expr(1),
            IrType::Bool,
        );
        let body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::Undef,
            vec![IrType::I32],
            vec![TypedStmt::If {
                cond,
                then_body: vec![TypedStmt::Assign {
                    slot: 0,
                    val: int_const_expr(0),
                }],
                else_body: Vec::new(),
            }],
        );
        assert!(body.windows(2).any(|w| w == [0x04, BLOCK_VOID]));
        assert!(
            !body.contains(&0x05),
            "empty else must be omitted: {body:?}"
        );
    }

    #[test]
    fn swaps_negated_bool_if_branches_without_emitting_eqz() {
        let ts = r#"
function pick(flag: boolean, a: number, b: number): number {
  let n: number = a;
  if (!flag) {
    n = a + 1.5;
  } else {
    n = b + 2.5;
  }
  return n;
}
function drop(flag: boolean, n: number): number {
  if (!flag) {
    n = n + 3.5;
  }
  return n;
}
"#;
        let swapped = emit_named_fn_body(ts, "pick");
        assert!(
            swapped.contains(&0x05),
            "non-empty else must emit the else byte: {swapped:?}"
        );
        assert!(
            !swapped.contains(&0x45),
            "swapped bool if must emit zero i32.eqz: {swapped:?}"
        );
        let no_else = emit_named_fn_body(ts, "drop");
        assert!(
            !no_else.contains(&0x05),
            "empty else must omit the else byte: {no_else:?}"
        );
    }

    #[test]
    fn lifts_otherwise_branch_of_returning_if_without_else_byte() {
        let ts = r#"
function pick(flag: boolean): number {
  if (flag) {
    return 1;
  } else {
    return 2;
  }
}
"#;
        let body = emit_named_fn_body(ts, "pick");
        assert!(
            body.windows(2).any(|w| w == [0x04, BLOCK_VOID]),
            "lifted then branch must keep a void if: {body:?}"
        );
        assert!(
            !body.contains(&0x05),
            "returning then branch must lift else without 0x05: {body:?}"
        );
        assert_eq!(
            body.iter().filter(|&&byte| byte == 0x0F).count(),
            2,
            "both return paths must emit 0x0F: {body:?}"
        );
    }

    #[test]
    fn patches_local_set_to_tee_before_if_condition_and_return() {
        let if_body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32, IrType::I32],
            vec![
                TypedStmt::Let {
                    slot: 1,
                    ty: IrType::I32,
                    init: bin(
                        BinOp::Add,
                        local(0, IrType::I32),
                        int_const_expr(1),
                        IrType::I32,
                    ),
                },
                TypedStmt::If {
                    cond: local(1, IrType::I32),
                    then_body: vec![TypedStmt::Return(Some(local(0, IrType::I32)))],
                    else_body: Vec::new(),
                },
                TypedStmt::Return(Some(local(0, IrType::I32))),
            ],
        );
        assert!(
            if_body.windows(2).any(|w| w == [0x22, 0x01]),
            "expected local.tee for if condition: {if_body:?}"
        );
        assert!(
            !if_body.windows(2).any(|w| w == [0x21, 0x01]),
            "local.set must be patched for if condition: {if_body:?}"
        );
        assert!(
            !if_body.windows(2).any(|w| w == [0x20, 0x01]),
            "local.get must be elided for if condition: {if_body:?}"
        );

        let ret_body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32, IrType::I32],
            vec![
                TypedStmt::Assign {
                    slot: 1,
                    val: int_const_expr(5),
                },
                TypedStmt::Return(Some(local(1, IrType::I32))),
            ],
        );
        assert!(
            ret_body.windows(2).any(|w| w == [0x22, 0x01]),
            "expected local.tee for return: {ret_body:?}"
        );
        assert!(
            !ret_body.windows(2).any(|w| w == [0x21, 0x01]),
            "local.set must be patched for return: {ret_body:?}"
        );
        assert!(
            !ret_body.windows(2).any(|w| w == [0x20, 0x01]),
            "local.get must be elided for return: {ret_body:?}"
        );
    }

    #[test]
    fn elides_double_negation_for_bool_but_keeps_f64() {
        let while_body = emit_test_fn(
            vec![("b", IrType::Bool)],
            IrType::Undef,
            vec![IrType::Bool],
            vec![TypedStmt::While {
                cond: not(local(0, IrType::Bool)),
                body: Vec::new(),
            }],
        );
        assert!(
            while_body.windows(4).any(|w| w == [0x20, 0x00, 0x0D, 0x01]),
            "expected inverted !b branch on bare local.get: {while_body:?}"
        );
        assert!(
            !while_body.contains(&0x45),
            "eqz must be elided for bool inversion: {while_body:?}"
        );

        let ret_body = emit_test_fn(
            vec![("b", IrType::Bool)],
            IrType::Bool,
            vec![IrType::Bool],
            vec![TypedStmt::Return(Some(not(not(local(0, IrType::Bool)))))],
        );
        assert!(
            ret_body.windows(3).any(|w| w == [0x20, 0x00, 0x0F]),
            "expected !!b return on bare local.get: {ret_body:?}"
        );
        assert!(
            !ret_body.contains(&0x45),
            "double eqz must be elided for bool: {ret_body:?}"
        );

        let f64_body = emit_test_fn(
            vec![("x", IrType::F64)],
            IrType::Bool,
            vec![IrType::F64],
            vec![TypedStmt::Return(Some(not(not(local(0, IrType::F64)))))],
        );
        assert!(
            f64_body.iter().filter(|&&b| b == 0x45).count() >= 2,
            "f64 double negation must keep both eqz: {f64_body:?}"
        );
    }

    #[test]
    fn folds_negated_i32_add_and_double_neg_to_wasmgc_sub_and_local_get() {
        let params = [("x", IrType::I32), ("y", IrType::I32)];
        let sub_body = emit_lowered_body("return x + (-y);", &params, IrType::I32);
        assert_eq!(
            sub_body,
            vec![0x00, 0x20, 0x00, 0x20, 0x01, 0x6B, 0x0F, 0x0B],
            "x + (-y) must emit one i32.sub with no negation constant"
        );
        let double_neg = emit_lowered_body("return -(-x);", &params, IrType::I32);
        assert_eq!(
            double_neg,
            vec![0x00, 0x20, 0x00, 0x0F, 0x0B],
            "-(-x) must emit a plain local.get"
        );
    }

    #[test]
    fn compiles_folded_bool_and_dead_loops_to_wasmgc() {
        let ts = r#"
function pick(n: number, flag: boolean): number {
  while (false) {
    n = 1.0;
  }
  if (flag) {
    n = n + 2.0;
  } else {
    n = n + 2.0;
  }
  if (flag && false) {
    n = 4.0;
  }
  return n;
}
"#;
        let art = compile_ts_wasmgc("pick.ts", ts).expect("compile WasmGC");
        assert_eq!(art.exported_fns, vec!["pick"]);
        assert_eq!(
            read_custom_section(&art.wasm, KS_WASMGC_ABI_SECTION),
            Some(&[1u8][..])
        );
        let f64_const = |v: f64| {
            let mut bytes = [0u8; 9];
            bytes[0] = 0x44;
            bytes[1..].copy_from_slice(&v.to_le_bytes());
            bytes
        };
        let twos = art.wasm.windows(9).filter(|w| *w == f64_const(2.0)).count();
        assert_eq!(twos, 1, "identical if branch must emit one add: {art:?}");
        assert!(
            !art.wasm.windows(9).any(|w| w == f64_const(1.0)),
            "dead while body must be dropped"
        );
        assert!(
            !art.wasm.windows(9).any(|w| w == f64_const(4.0)),
            "dead bool if body must be dropped"
        );
    }

    #[test]
    fn propagates_immutable_const_limit_into_while_condition() {
        let ts = r#"
function countTo(): number {
  let limit: number = 10;
  let i: number = 0;
  while (i < limit) {
    i = i + 1;
  }
  return i;
}
function countMutated(): number {
  let limit: number = 10;
  let i: number = 0;
  while (i < limit) {
    limit = 12;
    i = i + 1;
  }
  return limit;
}
"#;
        let art = compile_ts_wasmgc("count.ts", ts).expect("compile WasmGC");
        assert_eq!(art.exported_fns, vec!["countTo", "countMutated"]);
        let body = emit_named_fn_body(ts, "countTo");
        assert_eq!(
            &body[..3],
            &[1, 1, VAL_I32][..],
            "only the loop counter local must be declared: {body:?}"
        );
        assert!(
            body.windows(6)
                .any(|w| w == [0x20, 0x00, 0x41, 0x0A, 0x4E, 0x0D]),
            "expected fused i < 10 check with i32.const 10: {body:?}"
        );
        let mutated = emit_named_fn_body(ts, "countMutated");
        assert_eq!(
            &mutated[..3],
            &[1, 2, VAL_I32][..],
            "mutated limit must keep two locals: {mutated:?}"
        );
        assert!(
            mutated.windows(2).any(|w| w == [0x41, 0x0A]),
            "mutated limit must still initialize 10: {mutated:?}"
        );
    }

    #[test]
    fn emits_i32_neg_and_bitnot_with_expected_opcodes() {
        let x = local(0, IrType::I32);
        let neg = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Un {
                op: UnOp::Neg,
                val: Box::new(x.clone()),
            },
        };
        let body = emit_test_fn(
            vec![("x", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(neg))],
        );
        assert!(
            body.windows(6)
                .any(|w| w == [0x41, 0x00, 0x20, 0x00, 0x6B, 0x0F]),
            "expected 0 - x: {body:?}"
        );
        assert!(
            !body.contains(&0x6C),
            "i32.mul must not be emitted for i32 neg: {body:?}"
        );

        let bitnot = TypedExpr {
            ty: IrType::I32,
            kind: ExprKind::Un {
                op: UnOp::BitNot,
                val: Box::new(x),
            },
        };
        let body = emit_test_fn(
            vec![("x", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(bitnot))],
        );
        assert!(
            body.windows(6)
                .any(|w| w == [0x20, 0x00, 0x41, 0x7F, 0x73, 0x0F]),
            "expected x ^ -1: {body:?}"
        );
    }

    #[test]
    fn prunes_dead_statements_after_return_in_bodies() {
        let cond = bin(
            BinOp::Ge,
            local(0, IrType::I32),
            int_const_expr(1),
            IrType::Bool,
        );
        let body = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![
                TypedStmt::If {
                    cond,
                    then_body: vec![
                        TypedStmt::Return(Some(int_const_expr(1))),
                        TypedStmt::Assign {
                            slot: 0,
                            val: int_const_expr(42),
                        },
                    ],
                    else_body: Vec::new(),
                },
                TypedStmt::Return(Some(local(0, IrType::I32))),
                TypedStmt::Assign {
                    slot: 0,
                    val: int_const_expr(43),
                },
            ],
        );
        assert!(
            !body.windows(2).any(|w| w == [0x41, 0x2A]),
            "dead assign after then-body return must be pruned: {body:?}"
        );
        assert!(
            !body.windows(2).any(|w| w == [0x41, 0x2B]),
            "dead assign after top-level return must be pruned: {body:?}"
        );
        assert_eq!(
            body.iter().filter(|&&b| b == 0x0F).count(),
            2,
            "expected two returns: {body:?}"
        );

        let collapsed = emit_test_fn(
            vec![("n", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![
                TypedStmt::If {
                    cond: bin(
                        BinOp::Ge,
                        local(0, IrType::I32),
                        int_const_expr(1),
                        IrType::Bool,
                    ),
                    then_body: vec![TypedStmt::Return(Some(int_const_expr(10)))],
                    else_body: vec![TypedStmt::Return(Some(int_const_expr(20)))],
                },
                TypedStmt::Assign {
                    slot: 0,
                    val: int_const_expr(43),
                },
            ],
        );
        assert!(
            !collapsed.windows(2).any(|w| w == [0x41, 0x2B]),
            "dead assign after unconditional return-if must be pruned: {collapsed:?}"
        );
        assert_eq!(
            collapsed.iter().filter(|&&b| b == 0x0F).count(),
            1,
            "expected a single collapsed return: {collapsed:?}"
        );
    }

    #[test]
    fn eliminates_dead_stores_before_wasmgc_encoding() {
        let ts = r#"
function fromLet(): number {
  let x: number = 1;
  x = 2;
  return x;
}
function fromAssign(x: number): number {
  x = 1;
  x = 2;
  return x;
}
"#;
        for name in ["fromLet", "fromAssign"] {
            let body = emit_named_fn_body(ts, name);
            assert!(
                !body.windows(2).any(|w| w == [0x41, 0x01]),
                "dead i32.const 1 must not be emitted for {name}: {body:?}"
            );
            assert!(
                !body.contains(&0x21),
                "dead local.set must not be emitted for {name}: {body:?}"
            );
            assert!(
                body.windows(2).any(|w| w == [0x41, 0x02]),
                "surviving i32.const 2 must be emitted for {name}: {body:?}"
            );
        }
    }

    #[test]
    fn folds_nested_i32_ushr_constants_only_below_32_in_encoding() {
        let nested = |k1: i32, k2: i32| {
            bin(
                BinOp::Ushr,
                bin(
                    BinOp::Ushr,
                    local(0, IrType::I32),
                    int_const_expr(k1),
                    IrType::I32,
                ),
                int_const_expr(k2),
                IrType::I32,
            )
        };
        let folded = emit_test_fn(
            vec![("x", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(nested(2, 3)))],
        );
        assert!(
            folded.windows(3).any(|w| w == [0x41, 0x05, 0x76]),
            "expected single i32.const 5; i32.shr_u: {folded:?}"
        );
        assert_eq!(
            folded.iter().filter(|&&b| b == 0x76).count(),
            1,
            "nested ushr below 32 must emit one shift: {folded:?}"
        );
        let kept = emit_test_fn(
            vec![("x", IrType::I32)],
            IrType::I32,
            vec![IrType::I32],
            vec![TypedStmt::Return(Some(nested(20, 20)))],
        );
        assert_eq!(
            kept.iter().filter(|&&b| b == 0x76).count(),
            2,
            "nested ushr sum >= 32 must keep two shifts: {kept:?}"
        );
        assert!(
            !kept.windows(3).any(|w| w == [0x41, 0x05, 0x76]),
            "sum 40 must not fold to shift by 5: {kept:?}"
        );
    }

    #[test]
    fn folds_nonneg_i32_mod_pow2_to_and_in_encoding() {
        let ts = r#"
function masked(x: number): number {
  return (x & 255) % 8;
}
function unmasked(x: number): number {
  const y = x | 0;
  return y % 8;
}
"#;
        let masked = emit_named_fn_body(ts, "masked");
        assert!(
            masked.windows(3).any(|w| w == [0x41, 0x07, 0x71]),
            "expected i32.const 7; i32.and: {masked:?}"
        );
        assert!(
            !masked.contains(&0x6F),
            "i32.rem_s must be folded away: {masked:?}"
        );
        let unmasked = emit_named_fn_body(ts, "unmasked");
        assert!(
            unmasked.windows(3).any(|w| w == [0x41, 0x08, 0x6F]),
            "unmasked x % 8 must keep i32.rem_s: {unmasked:?}"
        );
    }

    #[test]
    fn folds_pure_i32_self_ops_to_constants_but_keeps_f64_eq() {
        let ts = r#"
function sameXor(n: number): number {
  const x: number = n | 0;
  return x ^ x;
}
function sameEq(n: number): boolean {
  const x: number = n | 0;
  return x === x;
}
function f64Eq(y: number): boolean {
  return y === y;
}
"#;
        let xor = emit_named_fn_body(ts, "sameXor");
        assert!(
            xor.windows(2).any(|w| w == [0x41, 0x00]),
            "expected i32.const 0 for x ^ x: {xor:?}"
        );
        assert!(
            !xor.contains(&0x73),
            "i32.xor must be eliminated for x ^ x: {xor:?}"
        );
        let eq = emit_named_fn_body(ts, "sameEq");
        assert!(
            eq.windows(2).any(|w| w == [0x41, 0x01]),
            "expected i32.const 1 for x === x: {eq:?}"
        );
        assert!(
            !eq.contains(&0x46),
            "i32.eq must be eliminated for x === x: {eq:?}"
        );
        let f64_eq = emit_named_fn_body(ts, "f64Eq");
        assert!(
            f64_eq.contains(&0x61),
            "f64 y === y must keep f64.eq: {f64_eq:?}"
        );
    }

    #[test]
    fn folds_zero_and_neg_one_shifts_at_wasmgc_encoding() {
        let zero = emit_lowered_body("return 0 >>> y;", &[("y", IrType::I32)], IrType::I32);
        assert!(
            zero.windows(2).any(|w| w == [0x41, 0x00]),
            "expected i32.const 0 for 0 >>> y: {zero:?}"
        );
        assert!(
            !zero.contains(&0x76),
            "0 >>> y must not emit i32.shr_u: {zero:?}"
        );
        let neg = emit_lowered_body("return (-1) >> y;", &[("y", IrType::I32)], IrType::I32);
        assert!(
            neg.windows(2).any(|w| w == [0x41, 0x7F]),
            "expected i32.const -1 for (-1) >> y: {neg:?}"
        );
        assert!(
            !neg.contains(&0x75),
            "(-1) >> y must not emit i32.shr_s: {neg:?}"
        );
        let kept = emit_lowered_body("return (-1) >>> y;", &[("y", IrType::I32)], IrType::I32);
        assert!(
            kept.contains(&0x76),
            "(-1) >>> y must keep i32.shr_u: {kept:?}"
        );
    }
}
