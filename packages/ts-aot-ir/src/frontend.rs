// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! TypeScript frontend and SSA IR builder for `ts-aot-ir`. Strips TS annotations into valid JS,
//! builds backend-agnostic Typed SSA `ModuleIr`, and records boundary downgrades (all 8
//! `DowngradeReason` codes). Accepts optional external `tsrs` type overrides via `ExternalTypes`.

use rustc_hash::FxHashMap;

use crate::ir::{
    BlockId, BlockIr, FnId, FnIr, GuardKind, Inst, InstKind, ModuleIr, Terminator, ValueId,
};
use crate::typed_hir::{HirContext, lower_body};
use crate::types::{
    AotReport, Diagnostic, DowngradeReason, IrType, ShapeDef, ShapeId, Span, Tier, TypedArrayKind,
};

/// External resolved type information supplied by an in-process `tsrs` + `rolldown` frontend.
#[derive(Clone, Debug, Default)]
pub struct ExternalTypes {
    /// Additional closed shapes resolved across imported `.d.ts` / modules.
    pub shapes: FxHashMap<String, Vec<(String, IrType)>>,
    /// Resolved function return types across module boundaries (`fn_name -> IrType`).
    pub fn_returns: FxHashMap<String, IrType>,
    /// Package specifiers whose `.d.ts` types are known and sound (everything else flags
    /// `UNTYPED_NPM_DEP`).
    pub typed_packages: Vec<String>,
}

impl ExternalTypes {
    /// Parses a minimal `ExternalTypes` JSON payload (`typed_packages`, `fn_returns`, `shapes`).
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let mut out = Self::default();
        if let Some(arr) = extract_json_section(raw, "\"typed_packages\"", '[', ']') {
            for s in extract_json_strings(arr) {
                out.typed_packages.push(s);
            }
        }
        if let Some(obj) = extract_json_section(raw, "\"fn_returns\"", '{', '}') {
            for (k, v) in extract_json_string_pairs(obj) {
                out.fn_returns.insert(k, parse_simple_type(&v));
            }
        }
        if let Some(obj) = extract_json_section(raw, "\"shapes\"", '{', '}') {
            parse_json_shapes(obj, &mut out.shapes);
        }
        Ok(out)
    }
}

fn parse_simple_type(name: &str) -> IrType {
    if let Some(inner) = name.strip_suffix("[]") {
        return IrType::Array(Box::new(parse_simple_type(inner)));
    }
    if let Some(kind) = TypedArrayKind::from_name(name) {
        return IrType::TypedArray(kind);
    }
    match name {
        "i32" => IrType::I32,
        "number" | "f64" => IrType::F64,
        "boolean" => IrType::Bool,
        "string" => IrType::Str,
        "null" => IrType::Null,
        "undefined" | "void" => IrType::Undef,
        "any" => IrType::Any,
        "unknown" => IrType::Unknown,
        other => IrType::Struct(other.to_owned()),
    }
}

fn extract_json_section<'a>(raw: &'a str, key: &str, open: char, close: char) -> Option<&'a str> {
    let at = raw.find(key)? + key.len();
    let rest = &raw[at..];
    let start_off = rest.find(open)?;
    let bytes = rest.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut i = start_off;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_str = !in_str;
        } else if !in_str && c == open {
            depth += 1;
        } else if !in_str && c == close {
            depth -= 1;
            if depth == 0 {
                return Some(&rest[start_off + 1..i]);
            }
        }
        i += 1;
    }
    None
}

fn extract_json_strings(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i + 1;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            if i <= bytes.len() {
                out.push(src[start..i].to_owned());
            }
        }
        i += 1;
    }
    out
}

fn extract_json_string_pairs(src: &str) -> Vec<(String, String)> {
    let strs = extract_json_strings(src);
    strs.chunks_exact(2)
        .map(|pair| (pair[0].clone(), pair[1].clone()))
        .collect()
}

fn parse_json_shapes(src: &str, out: &mut FxHashMap<String, Vec<(String, IrType)>>) {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i + 1;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let shape_name = src[start..i.min(bytes.len())].to_owned();
            if let Some(body) = extract_json_section(&src[i..], ":", '{', '}') {
                let fields = extract_json_string_pairs(body)
                    .into_iter()
                    .map(|(k, v)| (k, parse_simple_type(&v)))
                    .collect();
                out.insert(shape_name, fields);
                i += body.len() + 2;
            }
        }
        i += 1;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TokKind {
    Ident,
    Num,
    Str,
    Regex,
    Punct,
}

#[derive(Clone, Debug)]
struct Tok {
    kind: TokKind,
    start: usize,
    end: usize,
    line: u32,
    col: u32,
}

/// Lowers TypeScript source into a backend-agnostic `ModuleIr` with stripped JS and diagnostics.
pub fn lower_ts_to_ir(file: &str, ts: &str, ext: Option<&ExternalTypes>) -> ModuleIr {
    let toks = lex(ts);
    let mut module = ModuleIr {
        file: file.to_owned(),
        js_source: String::new(),
        shapes: Vec::new(),
        shape_by_name: FxHashMap::default(),
        functions: Vec::new(),
        fn_by_name: FxHashMap::default(),
        report: AotReport::default(),
    };
    if let Some(ext) = ext {
        register_external_shapes(&mut module, ext);
    }
    let mut edits: Vec<(usize, usize)> = Vec::new();
    let mut body_spans: Vec<Option<(usize, usize)>> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let text = slice(ts, &toks[i]);
        if text == "import" && is_stmt_boundary(ts, &toks, i) {
            i = scan_import(ts, &toks, i, ext, &mut module);
            continue;
        }
        if text == "export" && is_stmt_boundary(ts, &toks, i) {
            if i + 1 < toks.len() && slice(ts, &toks[i + 1]) == "function" {
                edits.push((toks[i].start, toks[i + 1].start));
                let (next, span) = parse_function(ts, &toks, i + 1, true, &mut module, &mut edits);
                body_spans.push(span);
                i = next;
                continue;
            }
            if i + 1 < toks.len() && slice(ts, &toks[i + 1]) == "{" {
                i = find_matching_brace(ts, &toks, i + 1);
                continue;
            }
        }
        if is_ts_interface(ts, &toks, i) {
            i = parse_interface(ts, &toks, i, &mut module, &mut edits);
            continue;
        }
        if is_ts_type_alias(ts, &toks, i) {
            i = parse_type_alias(ts, &toks, i, &mut module, &mut edits);
            continue;
        }
        if text == "function" && (i == 0 || slice(ts, &toks[i - 1]) != ".") {
            let (next, span) = parse_function(ts, &toks, i, false, &mut module, &mut edits);
            body_spans.push(span);
            i = next;
            continue;
        }
        if matches!(text, "let" | "const" | "var")
            && (i == 0 || !matches!(slice(ts, &toks[i - 1]), "." | "?" | ":"))
            && let Some(next) = try_strip_var_type(ts, &toks, i, &module, &mut edits)
        {
            i = next;
            continue;
        }
        if is_ts_as_cast(ts, &toks, i)
            && let Some((next, _)) = parse_type_expr(ts, &toks, i + 1, &module)
        {
            edits.push((toks[i].start, toks[next - 1].end));
            i = next;
            continue;
        }
        i += 1;
    }
    module.js_source = apply_removals(ts, &edits);
    attach_typed_bodies(ts, &edits, &body_spans, &mut module);
    module
}

fn attach_typed_bodies(
    ts: &str,
    edits: &[(usize, usize)],
    body_spans: &[Option<(usize, usize)>],
    module: &mut ModuleIr,
) {
    let fn_sigs: FxHashMap<String, (FnId, IrType)> = module
        .functions
        .iter()
        .map(|f| (f.name.clone(), (f.id, f.ret.clone())))
        .collect();
    let ctx = HirContext {
        shapes: &module.shapes,
        shape_by_name: &module.shape_by_name,
        fn_sigs: &fn_sigs,
    };
    for (func, span) in module.functions.iter_mut().zip(body_spans) {
        if func.has_unsafe_boundary && !func.exported {
            continue;
        }
        let Some((start, end)) = *span else {
            continue;
        };
        let local_edits: Vec<(usize, usize)> = edits
            .iter()
            .filter(|&&(s, e)| s >= start && e <= end)
            .map(|&(s, e)| (s - start, e - start))
            .collect();
        let stripped_body = apply_removals(&ts[start..end], &local_edits);
        let params: Vec<(String, IrType)> = func
            .params
            .iter()
            .map(|(n, t, _)| (n.clone(), t.clone()))
            .collect();
        func.typed_body = lower_body(&stripped_body, &params, &ctx);
    }
}

fn register_external_shapes(module: &mut ModuleIr, ext: &ExternalTypes) {
    let mut names: Vec<&String> = ext.shapes.keys().collect();
    names.sort();
    for name in names {
        let id = ShapeId(module.shapes.len() as u32);
        module.shape_by_name.insert(name.clone(), id);
        module.shapes.push(ShapeDef {
            id,
            name: name.clone(),
            fields: ext.shapes[name].clone(),
            closed: true,
        });
    }
}

fn scan_import(
    ts: &str,
    toks: &[Tok],
    start: usize,
    ext: Option<&ExternalTypes>,
    module: &mut ModuleIr,
) -> usize {
    // Dynamic `import(...)` or `import.meta` is an expression, not an import declaration.
    if toks
        .get(start + 1)
        .is_some_and(|t| matches!(slice(ts, t), "(" | "."))
    {
        return start + 1;
    }
    let mut i = start + 1;
    while i < toks.len() && slice(ts, &toks[i]) != ";" {
        if toks[i].kind == TokKind::Str {
            let raw = slice(ts, &toks[i]);
            let spec = raw.trim_matches(|c| c == '"' || c == '\'');
            let is_relative = spec.starts_with('.') || spec.starts_with('/');
            let is_known = ext.is_some_and(|e| e.typed_packages.iter().any(|p| p == spec));
            if !is_relative && !is_known {
                module.report.diagnostics.push(Diagnostic {
                    file: module.file.clone(),
                    line: toks[i].line,
                    col: toks[i].col,
                    function: "<module>".into(),
                    tier: Tier::Tier3Dynamic,
                    reason: DowngradeReason::UntypedNpmDep,
                    impact: "module-boundary".into(),
                    hint: format!(
                        "provide .d.ts types for `{spec}` or wrap calls at a typed boundary"
                    ),
                });
            }
            i += 1;
            break;
        }
        i += 1;
    }
    if i < toks.len() && slice(ts, &toks[i]) == ";" {
        i += 1;
    }
    i.min(toks.len())
}

fn parse_type_alias(
    ts: &str,
    toks: &[Tok],
    start_idx: usize,
    module: &mut ModuleIr,
    edits: &mut Vec<(usize, usize)>,
) -> usize {
    let span_start = toks[start_idx].start;
    let mut i = start_idx + 1;
    while i < toks.len() && slice(ts, &toks[i]) != ";" {
        if slice(ts, &toks[i]) == "Record" {
            module.report.diagnostics.push(Diagnostic {
                file: module.file.clone(),
                line: toks[i].line,
                col: toks[i].col,
                function: "<module>".into(),
                tier: Tier::Tier2Guarded,
                reason: DowngradeReason::OpenObjectShape,
                impact: "type-alias".into(),
                hint: "prefer a closed interface with fixed fields over `Record<string, T>`".into(),
            });
        }
        i += 1;
    }
    let span_end = toks.get(i).map_or(ts.len(), |t| t.end);
    edits.push((span_start, span_end));
    (i + 1).min(toks.len())
}

fn parse_interface(
    ts: &str,
    toks: &[Tok],
    start_idx: usize,
    module: &mut ModuleIr,
    edits: &mut Vec<(usize, usize)>,
) -> usize {
    let span_start = toks[start_idx].start;
    let Some(name_tok) = toks.get(start_idx + 1) else {
        return start_idx + 1;
    };
    let name = slice(ts, name_tok).to_owned();
    let mut i = start_idx + 2;
    if i >= toks.len() || slice(ts, &toks[i]) != "{" {
        return i;
    }
    i += 1;
    let mut fields = Vec::new();
    let mut closed = true;
    while i < toks.len() && slice(ts, &toks[i]) != "}" {
        // Index signature `[key: string]: T` makes the object shape open.
        if slice(ts, &toks[i]) == "[" {
            closed = false;
            module.report.diagnostics.push(Diagnostic {
                file: module.file.clone(),
                line: toks[i].line,
                col: toks[i].col,
                function: format!("interface {name}"),
                tier: Tier::Tier2Guarded,
                reason: DowngradeReason::OpenObjectShape,
                impact: "shape-layout".into(),
                hint: format!("remove index signature on `{name}` or use a Map for dynamic keys"),
            });
            while i < toks.len() && !matches!(slice(ts, &toks[i]), ";" | "}") {
                i += 1;
            }
            if i < toks.len() && slice(ts, &toks[i]) == ";" {
                i += 1;
            }
            continue;
        }
        if toks[i].kind != TokKind::Ident {
            i += 1;
            continue;
        }
        let field = slice(ts, &toks[i]).to_owned();
        i += 1;
        if i < toks.len() && slice(ts, &toks[i]) == ":" {
            i += 1;
            if let Some((next, ty)) = parse_type_expr(ts, toks, i, module) {
                fields.push((field, ty));
                i = next;
            }
        }
        if i < toks.len() && matches!(slice(ts, &toks[i]), ";" | ",") {
            i += 1;
        }
    }
    let span_end = toks.get(i).map_or(ts.len(), |t| t.end);
    edits.push((span_start, span_end));
    let id = ShapeId(module.shapes.len() as u32);
    module.shape_by_name.insert(name.clone(), id);
    module.shapes.push(ShapeDef {
        id,
        name,
        fields,
        closed,
    });
    (i + 1).min(toks.len())
}

fn parse_function(
    ts: &str,
    toks: &[Tok],
    fn_idx: usize,
    exported: bool,
    module: &mut ModuleIr,
    edits: &mut Vec<(usize, usize)>,
) -> (usize, Option<(usize, usize)>) {
    let Some(name_tok) = toks.get(fn_idx + 1).filter(|t| t.kind == TokKind::Ident) else {
        return (fn_idx + 1, None);
    };
    let fn_name = slice(ts, name_tok).to_owned();
    let mut i = fn_idx + 2;
    if i >= toks.len() || slice(ts, &toks[i]) != "(" {
        return (i, None);
    }
    i += 1;
    let mut params = Vec::new();
    let mut depth = 0i32;
    let mut in_default = false;
    while i < toks.len() {
        let tok_txt = slice(ts, &toks[i]);
        if depth == 0 && tok_txt == ")" {
            break;
        }
        if matches!(tok_txt, "(" | "{" | "[") {
            depth += 1;
            i += 1;
            continue;
        }
        if matches!(tok_txt, ")" | "}" | "]") {
            depth -= 1;
            i += 1;
            continue;
        }
        if depth > 0 {
            i += 1;
            continue;
        }
        if tok_txt == "," {
            in_default = false;
            i += 1;
            continue;
        }
        if tok_txt == "=" {
            in_default = true;
            i += 1;
            continue;
        }
        if in_default || toks[i].kind != TokKind::Ident {
            i += 1;
            continue;
        }
        let p_name = tok_txt.to_owned();
        let p_tok = toks[i].clone();
        i += 1;
        let mut p_ty = IrType::Any;
        if i < toks.len() && slice(ts, &toks[i]) == ":" {
            let colon_start = toks[i].start;
            if let Some((next, ty)) = parse_type_expr(ts, toks, i + 1, module) {
                edits.push((colon_start, toks[next - 1].end));
                p_ty = ty;
                i = next;
            }
        }
        let tier = param_tier(&p_ty, exported);
        if matches!(p_ty, IrType::Any | IrType::Unknown) {
            module.report.diagnostics.push(Diagnostic {
                file: module.file.clone(),
                line: p_tok.line,
                col: p_tok.col,
                function: fn_name.clone(),
                tier: Tier::Tier3Dynamic,
                reason: DowngradeReason::AnyEscape,
                impact: "function-entry".into(),
                hint: format!(
                    "replace `{p_name}: {}` with a concrete type or validate at entry",
                    if p_ty == IrType::Any {
                        "any"
                    } else {
                        "unknown"
                    }
                ),
            });
        }
        params.push((p_name, p_ty, tier));
    }
    if i < toks.len() && slice(ts, &toks[i]) == ")" {
        i += 1;
    }
    let mut ret = IrType::Any;
    if i < toks.len() && slice(ts, &toks[i]) == ":" {
        let colon_start = toks[i].start;
        if let Some((next, ty)) = parse_type_expr(ts, toks, i + 1, module) {
            edits.push((colon_start, toks[next - 1].end));
            ret = ty;
            i = next;
        }
    }

    let mut locals = FxHashMap::default();
    let mut calls_to = Vec::new();
    let mut insts = Vec::new();
    let mut next_val = 0u32;
    let mut param_vals = FxHashMap::default();
    for (idx, (p_name, p_ty, tier)) in params.iter().enumerate() {
        let id = ValueId(next_val);
        next_val += 1;
        insts.push(Inst {
            id,
            kind: InstKind::Param(idx as u32),
            ty: p_ty.clone(),
            tier: *tier,
            span: None,
            in_loop: false,
        });
        param_vals.insert(p_name.clone(), id);
        if *tier == Tier::Tier2Guarded && p_ty.is_known() {
            let gid = ValueId(next_val);
            next_val += 1;
            insts.push(Inst {
                id: gid,
                kind: InstKind::Guard {
                    kind: GuardKind::Type(p_ty.clone()),
                    val: id,
                    index: None,
                    eliminated: false,
                },
                ty: p_ty.clone(),
                tier: Tier::Tier2Guarded,
                span: None,
                in_loop: false,
            });
        }
    }

    let mut has_unsafe =
        exported || !ret.is_known() || params.iter().any(|(_, t, _)| !t.is_known());
    let mut body_span = None;
    if i < toks.len() && slice(ts, &toks[i]) == "{" {
        let open_end = toks[i].end;
        let body_end = find_matching_brace(ts, toks, i);
        let close_start = toks
            .get(body_end.saturating_sub(1))
            .map_or(ts.len(), |t| t.start);
        if open_end <= close_start {
            body_span = Some((open_end, close_start));
        }
        let mut bctx = BodyScan {
            ts,
            toks,
            fn_name: &fn_name,
            params: &params,
            param_vals: &param_vals,
            module,
            locals: &mut locals,
            calls_to: &mut calls_to,
            insts: &mut insts,
            next_val: &mut next_val,
            edits,
        };
        has_unsafe |= scan_body(&mut bctx, i + 1, body_end);
        i = body_end;
    }

    let fn_id = FnId(module.functions.len() as u32);
    module.fn_by_name.insert(fn_name.clone(), fn_id);
    module.functions.push(FnIr {
        id: fn_id,
        name: fn_name,
        exported,
        params,
        ret,
        blocks: vec![BlockIr {
            id: BlockId(0),
            insts,
            term: Terminator::Return(None),
        }],
        typed_body: None,
        locals,
        has_unsafe_boundary: has_unsafe,
        calls_to,
    });
    (i, body_span)
}

struct BodyScan<'a> {
    ts: &'a str,
    toks: &'a [Tok],
    fn_name: &'a str,
    params: &'a [(String, IrType, Tier)],
    param_vals: &'a FxHashMap<String, ValueId>,
    module: &'a mut ModuleIr,
    locals: &'a mut FxHashMap<String, (IrType, Tier)>,
    calls_to: &'a mut Vec<String>,
    insts: &'a mut Vec<Inst>,
    next_val: &'a mut u32,
    edits: &'a mut Vec<(usize, usize)>,
}

fn scan_body(b: &mut BodyScan<'_>, start: usize, end: usize) -> bool {
    let mut has_unsafe = false;
    let mut loop_depth = 0u32;
    let mut i = start;
    while i < end {
        let text = slice(b.ts, &b.toks[i]);
        if matches!(text, "for" | "while") {
            loop_depth += 1;
        } else if text == "}" && loop_depth > 0 {
            loop_depth -= 1;
        }
        let in_loop = loop_depth > 0;
        if matches!(text, "let" | "const" | "var")
            && (i == start || !matches!(slice(b.ts, &b.toks[i - 1]), "." | "?" | ":"))
        {
            i = scan_local_decl(b, i, end);
            continue;
        }
        if text == "delete" && i + 1 < end {
            has_unsafe = true;
            flag_delete_escape(b, i, in_loop);
        }
        if text == "JSON"
            && i + 2 < end
            && slice(b.ts, &b.toks[i + 1]) == "."
            && slice(b.ts, &b.toks[i + 2]) == "parse"
        {
            has_unsafe = true;
            record_json_parse(b, i, in_loop);
        }
        if i > start
            && is_ts_as_cast(b.ts, b.toks, i)
            && let Some((next, target_ty)) = parse_type_expr(b.ts, b.toks, i + 1, b.module)
        {
            has_unsafe = true;
            b.edits.push((b.toks[i].start, b.toks[next - 1].end));
            record_unsafe_cast(b, i, target_ty, in_loop);
            i = next;
            continue;
        }
        if text == "[" && i > start && i + 2 < end && slice(b.ts, &b.toks[i + 2]) == "]" {
            has_unsafe |= check_bracket_access(b, i, in_loop);
        }
        if b.toks[i].kind == TokKind::Ident
            && i + 1 < end
            && slice(b.ts, &b.toks[i + 1]) == "("
            && !matches!(text, "if" | "for" | "while" | "switch" | "catch" | "return")
        {
            if !b.calls_to.iter().any(|c| c == text) {
                b.calls_to.push(text.to_owned());
            }
            check_array_covariance(b, i, end, in_loop);
        }
        i += 1;
    }
    has_unsafe
}

fn flag_delete_escape(b: &mut BodyScan<'_>, idx: usize, in_loop: bool) {
    let target = slice(b.ts, &b.toks[idx + 1]);
    if let Some((_, IrType::Struct(shape_name), _)) = b.params.iter().find(|(n, _, _)| n == target)
        && let Some(&sid) = b.module.shape_by_name.get(shape_name)
    {
        b.module.shapes[sid.0 as usize].closed = false;
    }
    b.module.report.diagnostics.push(Diagnostic {
        file: b.module.file.clone(),
        line: b.toks[idx].line,
        col: b.toks[idx].col,
        function: b.fn_name.to_owned(),
        tier: Tier::Tier2Guarded,
        reason: DowngradeReason::OpenObjectShape,
        impact: if in_loop {
            "inside-loop".into()
        } else {
            "shape-escape".into()
        },
        hint: "avoid `delete obj.prop`; assign `undefined` or use a Map to keep closed shapes"
            .into(),
    });
}

fn record_json_parse(b: &mut BodyScan<'_>, idx: usize, in_loop: bool) {
    let id = ValueId(*b.next_val);
    *b.next_val += 1;
    b.insts.push(Inst {
        id,
        kind: InstKind::JsonParse { raw: ValueId(0) },
        ty: IrType::Any,
        tier: Tier::Tier2Guarded,
        span: Some(Span {
            file: b.module.file.clone(),
            line: b.toks[idx].line,
            col: b.toks[idx].col,
        }),
        in_loop,
    });
    b.module.report.diagnostics.push(Diagnostic {
        file: b.module.file.clone(),
        line: b.toks[idx].line,
        col: b.toks[idx].col,
        function: b.fn_name.to_owned(),
        tier: Tier::Tier2Guarded,
        reason: DowngradeReason::JsonParseUnvalidated,
        impact: if in_loop {
            "inside-loop".into()
        } else {
            "boundary-guard".into()
        },
        hint: "validate parsed JSON fields once at entry so inner loops stay Tier 1".into(),
    });
}

fn record_unsafe_cast(b: &mut BodyScan<'_>, idx: usize, target_ty: IrType, in_loop: bool) {
    let src_val = b
        .param_vals
        .get(slice(b.ts, &b.toks[idx - 1]))
        .copied()
        .unwrap_or(ValueId(0));
    let id = ValueId(*b.next_val);
    *b.next_val += 1;
    b.insts.push(Inst {
        id,
        kind: InstKind::UnsafeCast {
            val: src_val,
            target: target_ty.clone(),
        },
        ty: target_ty.clone(),
        tier: Tier::Tier2Guarded,
        span: Some(Span {
            file: b.module.file.clone(),
            line: b.toks[idx].line,
            col: b.toks[idx].col,
        }),
        in_loop,
    });
    let gid = ValueId(*b.next_val);
    *b.next_val += 1;
    b.insts.push(Inst {
        id: gid,
        kind: InstKind::Guard {
            kind: GuardKind::Type(target_ty.clone()),
            val: id,
            index: None,
            eliminated: false,
        },
        ty: target_ty,
        tier: Tier::Tier2Guarded,
        span: None,
        in_loop,
    });
    b.module.report.diagnostics.push(Diagnostic {
        file: b.module.file.clone(),
        line: b.toks[idx].line,
        col: b.toks[idx].col,
        function: b.fn_name.to_owned(),
        tier: Tier::Tier2Guarded,
        reason: DowngradeReason::UnsafeCast,
        impact: if in_loop {
            "inside-loop".into()
        } else {
            "boundary-guard".into()
        },
        hint: "replace `as T` cast with an explicit runtime type narrowing check".into(),
    });
}

fn check_bracket_access(b: &mut BodyScan<'_>, bracket_idx: usize, in_loop: bool) -> bool {
    let idx_name = slice(b.ts, &b.toks[bracket_idx + 1]);
    let obj_name = slice(b.ts, &b.toks[bracket_idx - 1]);
    let obj_ty = lookup_var_type(b.params, b.locals, obj_name);
    let idx_ty = lookup_var_type(b.params, b.locals, idx_name);
    let impact = if in_loop {
        "inside-loop".into()
    } else {
        "bounds-check".into()
    };

    if matches!(obj_ty, Some(IrType::Struct(_)))
        && matches!(idx_ty, Some(IrType::Str | IrType::Any))
    {
        if let Some(IrType::Struct(shape_name)) = obj_ty
            && let Some(&sid) = b.module.shape_by_name.get(&shape_name)
        {
            b.module.shapes[sid.0 as usize].closed = false;
        }
        b.module.report.diagnostics.push(Diagnostic {
            file: b.module.file.clone(),
            line: b.toks[bracket_idx].line,
            col: b.toks[bracket_idx].col,
            function: b.fn_name.to_owned(),
            tier: Tier::Tier3Dynamic,
            reason: DowngradeReason::DynamicPropertyKey,
            impact,
            hint: format!(
                "avoid `{obj_name}[{idx_name}]` dynamic key lookup on struct; use static field or Map"
            ),
        });
        return true;
    }

    let idx_is_param = b.params.iter().any(|(n, _, _)| n == idx_name);
    if idx_is_param && matches!(obj_ty, Some(IrType::Array(_) | IrType::TypedArray(_))) {
        let gid = ValueId(*b.next_val);
        *b.next_val += 1;
        b.insts.push(Inst {
            id: gid,
            kind: InstKind::Guard {
                kind: GuardKind::Bounds,
                val: b.param_vals.get(obj_name).copied().unwrap_or(ValueId(0)),
                index: b.param_vals.get(idx_name).copied(),
                eliminated: false,
            },
            ty: IrType::Bool,
            tier: Tier::Tier2Guarded,
            span: None,
            in_loop,
        });
        b.module.report.diagnostics.push(Diagnostic {
            file: b.module.file.clone(),
            line: b.toks[bracket_idx].line,
            col: b.toks[bracket_idx].col,
            function: b.fn_name.to_owned(),
            tier: Tier::Tier2Guarded,
            reason: DowngradeReason::UncheckedArrayIndex,
            impact,
            hint: format!(
                "guard `if ({idx_name} >= 0 && {idx_name} < {obj_name}.length)` or loop over length"
            ),
        });
        return true;
    }
    false
}

fn check_array_covariance(b: &mut BodyScan<'_>, ident_idx: usize, end: usize, in_loop: bool) {
    if ident_idx < 2 || slice(b.ts, &b.toks[ident_idx - 1]) != "." {
        return;
    }
    if slice(b.ts, &b.toks[ident_idx]) != "push" || ident_idx + 2 >= end {
        return;
    }
    let arr_name = slice(b.ts, &b.toks[ident_idx - 2]);
    let arg_name = slice(b.ts, &b.toks[ident_idx + 2]);
    let Some(IrType::Array(elem)) = lookup_var_type(b.params, b.locals, arr_name) else {
        return;
    };
    let Some(arg_ty) = lookup_var_type(b.params, b.locals, arg_name) else {
        return;
    };
    if elem.is_known() && !arg_ty.is_known() {
        b.module.report.diagnostics.push(Diagnostic {
            file: b.module.file.clone(),
            line: b.toks[ident_idx].line,
            col: b.toks[ident_idx].col,
            function: b.fn_name.to_owned(),
            tier: Tier::Tier2Guarded,
            reason: DowngradeReason::MutableArrayCovariance,
            impact: if in_loop {
                "inside-loop".into()
            } else {
                "array-mutation".into()
            },
            hint: format!(
                "narrow `{arg_name}` before pushing into typed array `{arr_name}` to keep packed storage"
            ),
        });
    }
}

fn lookup_var_type(
    params: &[(String, IrType, Tier)],
    locals: &FxHashMap<String, (IrType, Tier)>,
    name: &str,
) -> Option<IrType> {
    if let Some((ty, _)) = locals.get(name) {
        return Some(ty.clone());
    }
    params
        .iter()
        .find(|(n, _, _)| n == name)
        .map(|(_, ty, _)| ty.clone())
}

fn scan_local_decl(b: &mut BodyScan<'_>, idx: usize, end: usize) -> usize {
    let Some(name_tok) = b
        .toks
        .get(idx + 1)
        .filter(|t| t.kind == TokKind::Ident && t.line == b.toks[idx].line)
    else {
        return idx + 1;
    };
    let var_name = slice(b.ts, name_tok).to_owned();
    let i = idx + 2;
    if i < end && slice(b.ts, &b.toks[i]) == ":" {
        let colon_start = b.toks[i].start;
        if let Some((next, ty)) = parse_type_expr(b.ts, b.toks, i + 1, b.module)
            && valid_after_var_type(b.ts, b.toks, next)
        {
            b.edits.push((colon_start, b.toks[next - 1].end));
            let tier = if ty.is_known() {
                Tier::Tier1Proven
            } else {
                Tier::Tier3Dynamic
            };
            b.locals.insert(var_name, (ty, tier));
            return next;
        }
    }
    if i + 2 < end
        && slice(b.ts, &b.toks[i]) == "="
        && slice(b.ts, &b.toks[i + 1]) == "new"
        && let Some(kind) = TypedArrayKind::from_name(slice(b.ts, &b.toks[i + 2]))
    {
        b.locals
            .insert(var_name, (IrType::TypedArray(kind), Tier::Tier1Proven));
    }
    i
}

fn try_strip_var_type(
    ts: &str,
    toks: &[Tok],
    idx: usize,
    module: &ModuleIr,
    edits: &mut Vec<(usize, usize)>,
) -> Option<usize> {
    let name_tok = toks.get(idx + 1)?;
    if name_tok.kind != TokKind::Ident || name_tok.line != toks[idx].line {
        return None;
    }
    if toks.get(idx + 2).map(|t| slice(ts, t)) != Some(":") {
        return None;
    }
    let colon_start = toks[idx + 2].start;
    let (next, _) = parse_type_expr(ts, toks, idx + 3, module)?;
    if !valid_after_var_type(ts, toks, next) {
        return None;
    }
    edits.push((colon_start, toks[next - 1].end));
    Some(next)
}

fn valid_after_var_type(ts: &str, toks: &[Tok], next: usize) -> bool {
    let Some(tok) = toks.get(next) else {
        return true;
    };
    let prev = &toks[next - 1];
    tok.line > prev.line || matches!(slice(ts, tok), "=" | ";" | "," | ")" | "in" | "of")
}

fn param_tier(ty: &IrType, exported: bool) -> Tier {
    if !ty.is_known() {
        return Tier::Tier3Dynamic;
    }
    if exported {
        Tier::Tier2Guarded
    } else {
        Tier::Tier1Proven
    }
}

fn parse_type_expr(
    ts: &str,
    toks: &[Tok],
    start: usize,
    module: &ModuleIr,
) -> Option<(usize, IrType)> {
    let tok = toks.get(start)?;
    let (mut next, mut ty) = if slice(ts, tok) == "{" {
        let end = find_matching_brace(ts, toks, start);
        (end, IrType::Any)
    } else if tok.kind == TokKind::Ident {
        let name = slice(ts, tok);
        if name == "Record" && start + 1 < toks.len() && slice(ts, &toks[start + 1]) == "<" {
            let end = find_matching_angle(ts, toks, start + 1);
            (end, IrType::Any)
        } else {
            (start + 1, parse_base_type(name, module))
        }
    } else {
        return None;
    };
    while next + 1 < toks.len()
        && slice(ts, &toks[next]) == "["
        && slice(ts, &toks[next + 1]) == "]"
    {
        ty = IrType::Array(Box::new(ty));
        next += 2;
    }
    if next < toks.len()
        && slice(ts, &toks[next]) == "|"
        && let Some((after, rhs)) = parse_type_expr(ts, toks, next + 1, module)
    {
        let merged = if ty == rhs { ty } else { IrType::Any };
        return Some((after, merged));
    }
    Some((next, ty))
}

fn parse_base_type(name: &str, module: &ModuleIr) -> IrType {
    if let Some(kind) = TypedArrayKind::from_name(name) {
        return IrType::TypedArray(kind);
    }
    match name {
        "number" => IrType::F64,
        "boolean" => IrType::Bool,
        "string" => IrType::Str,
        "null" => IrType::Null,
        "undefined" | "void" => IrType::Undef,
        "any" => IrType::Any,
        "unknown" => IrType::Unknown,
        other if module.shape_by_name.contains_key(other) => IrType::Struct(other.to_owned()),
        other => IrType::Struct(other.to_owned()),
    }
}

fn find_matching_brace(ts: &str, toks: &[Tok], open_idx: usize) -> usize {
    let mut depth = 0i32;
    let mut i = open_idx;
    while i < toks.len() {
        match slice(ts, &toks[i]) {
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    toks.len()
}

fn find_matching_angle(ts: &str, toks: &[Tok], open_idx: usize) -> usize {
    let mut depth = 0i32;
    let mut i = open_idx;
    while i < toks.len() {
        match slice(ts, &toks[i]) {
            "<" => depth += 1,
            ">" => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    toks.len()
}

fn slice<'a>(src: &'a str, tok: &Tok) -> &'a str {
    &src[tok.start..tok.end]
}

fn is_js_keyword(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "throw"
            | "case"
            | "in"
            | "of"
            | "instanceof"
            | "typeof"
            | "void"
            | "delete"
            | "await"
            | "yield"
            | "new"
            | "else"
            | "do"
            | "var"
            | "let"
            | "const"
            | "function"
            | "class"
            | "import"
            | "export"
            | "from"
            | "default"
            | "try"
            | "catch"
            | "finally"
            | "while"
            | "for"
            | "if"
            | "switch"
            | "extends"
            | "static"
            | "get"
            | "set"
            | "async"
    )
}

fn is_stmt_boundary(ts: &str, toks: &[Tok], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = &toks[i - 1];
    let pt = slice(ts, prev);
    if matches!(pt, ";" | "{" | "}" | "export") {
        return true;
    }
    if toks[i].line <= prev.line {
        return false;
    }
    !matches!(
        pt,
        "." | ","
            | "("
            | "["
            | "="
            | ":"
            | "?"
            | "+"
            | "-"
            | "*"
            | "/"
            | "%"
            | "&"
            | "|"
            | "^"
            | "<"
            | ">"
            | "!"
            | "~"
            | "var"
            | "let"
            | "const"
            | "return"
            | "throw"
            | "case"
            | "new"
            | "typeof"
            | "void"
            | "delete"
            | "in"
            | "of"
            | "instanceof"
            | "yield"
            | "await"
            | "extends"
    )
}

fn is_ts_interface(ts: &str, toks: &[Tok], i: usize) -> bool {
    slice(ts, &toks[i]) == "interface"
        && is_stmt_boundary(ts, toks, i)
        && i + 2 < toks.len()
        && toks[i + 1].kind == TokKind::Ident
        && toks[i + 1].line == toks[i].line
        && slice(ts, &toks[i + 2]) == "{"
}

fn is_ts_type_alias(ts: &str, toks: &[Tok], i: usize) -> bool {
    if slice(ts, &toks[i]) != "type" || !is_stmt_boundary(ts, toks, i) || i + 2 >= toks.len() {
        return false;
    }
    if toks[i + 1].kind != TokKind::Ident || toks[i + 1].line != toks[i].line {
        return false;
    }
    if slice(ts, &toks[i + 2]) != "=" {
        return false;
    }
    !toks
        .get(i + 3)
        .is_some_and(|t| matches!(slice(ts, t), "=" | ">"))
}

fn is_ts_as_cast(ts: &str, toks: &[Tok], i: usize) -> bool {
    if slice(ts, &toks[i]) != "as" || i == 0 || i + 1 >= toks.len() {
        return false;
    }
    let prev = &toks[i - 1];
    if toks[i].line != prev.line || !is_expr_end(ts, prev) {
        return false;
    }
    let next = &toks[i + 1];
    if next.line != toks[i].line {
        return false;
    }
    let next_txt = slice(ts, next);
    if next.kind == TokKind::Ident && matches!(next_txt, "in" | "of" | "instanceof") {
        return false;
    }
    next.kind == TokKind::Ident || next_txt == "{"
}

fn is_expr_end(src: &str, tok: &Tok) -> bool {
    match tok.kind {
        TokKind::Num | TokKind::Str | TokKind::Regex => true,
        TokKind::Ident => !is_js_keyword(slice(src, tok)),
        TokKind::Punct => matches!(slice(src, tok), ")" | "]"),
    }
}

fn apply_removals(src: &str, edits: &[(usize, usize)]) -> String {
    let mut sorted = edits.to_vec();
    sorted.sort_unstable_by_key(|&(s, _)| s);
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    for (s, e) in sorted {
        if s < pos || e > src.len() {
            continue;
        }
        out.push_str(&src[pos..s]);
        pos = e;
    }
    out.push_str(&src[pos..]);
    out
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_regex_prev_keyword(word: &str) -> bool {
    matches!(
        word,
        "return"
            | "case"
            | "throw"
            | "typeof"
            | "void"
            | "delete"
            | "in"
            | "instanceof"
            | "of"
            | "new"
            | "yield"
            | "await"
            | "else"
            | "do"
    )
}

fn regex_allowed_after(src: &str, toks: &[Tok]) -> bool {
    let Some(prev) = toks.last() else {
        return true;
    };
    match prev.kind {
        TokKind::Num | TokKind::Str | TokKind::Regex => false,
        TokKind::Ident => is_regex_prev_keyword(slice(src, prev)),
        TokKind::Punct => {
            let txt = slice(src, prev);
            if matches!(txt, ")" | "]" | ".") {
                return false;
            }
            if matches!(txt, "+" | "-") && toks.len() >= 2 {
                let before = &toks[toks.len() - 2];
                if before.end == prev.start && slice(src, before) == txt {
                    return false;
                }
            }
            true
        }
    }
}

fn next_char_len(src: &str, i: usize) -> usize {
    src[i..].chars().next().map_or(1, char::len_utf8)
}

fn scan_ident(src: &str, mut i: usize) -> usize {
    let bytes = src.as_bytes();
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            if !is_ident_byte(b) {
                break;
            }
            i += 1;
            continue;
        }
        let Some(ch) = src[i..].chars().next() else {
            break;
        };
        if ch.is_whitespace() || ch == '\u{2028}' || ch == '\u{2029}' || ch == '\u{FEFF}' {
            break;
        }
        i += ch.len_utf8();
    }
    i
}

fn lex(src: &str) -> Vec<Tok> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1u32;
    let mut line_start = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            line_start = i;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b >= 0x80 {
            let ch = src[i..].chars().next().unwrap();
            let clen = ch.len_utf8();
            if ch == '\u{2028}' || ch == '\u{2029}' {
                line += 1;
                i += clen;
                line_start = i;
                continue;
            }
            if ch.is_whitespace() || ch == '\u{FEFF}' {
                i += clen;
                continue;
            }
            let col = (i - line_start) as u32 + 1;
            let start = i;
            i = scan_ident(src, i);
            out.push(Tok {
                kind: TokKind::Ident,
                start,
                end: i,
                line,
                col,
            });
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += next_char_len(src, i);
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i = skip_block_comment(src, i, &mut line, &mut line_start);
            continue;
        }
        let col = (i - line_start) as u32 + 1;
        let start = i;
        if b == b'/'
            && regex_allowed_after(src, &out)
            && let Some(end) = scan_regex(src, i)
        {
            i = end;
            out.push(Tok {
                kind: TokKind::Regex,
                start,
                end: i,
                line,
                col,
            });
            continue;
        }
        if b == b'"' || b == b'\'' {
            i = scan_string(src, i, b, &mut line, &mut line_start);
            out.push(Tok {
                kind: TokKind::Str,
                start,
                end: i,
                line,
                col,
            });
            continue;
        }
        if b == b'`' {
            i = scan_template(src, i, &mut line, &mut line_start);
            out.push(Tok {
                kind: TokKind::Str,
                start,
                end: i,
                line,
                col,
            });
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            i = scan_ident(src, i);
            out.push(Tok {
                kind: TokKind::Ident,
                start,
                end: i,
                line,
                col,
            });
            continue;
        }
        if b.is_ascii_digit() {
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            out.push(Tok {
                kind: TokKind::Num,
                start,
                end: i,
                line,
                col,
            });
            continue;
        }
        i += 1;
        out.push(Tok {
            kind: TokKind::Punct,
            start,
            end: i,
            line,
            col,
        });
    }
    out
}

fn skip_block_comment(src: &str, start: usize, line: &mut u32, line_start: &mut usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = start + 2;
    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
        if bytes[i] == b'\n' {
            *line += 1;
            *line_start = i + 1;
            i += 1;
            continue;
        }
        i += next_char_len(src, i);
    }
    (i + 2).min(bytes.len())
}

fn scan_regex(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b >= 0x80 {
            let ch = src[i..].chars().next()?;
            if ch == '\u{2028}' || ch == '\u{2029}' {
                return None;
            }
            i += ch.len_utf8();
            continue;
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() || bytes[i] == b'\n' || bytes[i] == b'\r' {
                return None;
            }
            let ch = src[i..].chars().next()?;
            if ch == '\u{2028}' || ch == '\u{2029}' {
                return None;
            }
            i += ch.len_utf8();
            continue;
        }
        if b == b'[' {
            in_class = true;
        } else if b == b']' && in_class {
            in_class = false;
        } else if b == b'/' && !in_class {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

fn scan_string(
    src: &str,
    start: usize,
    quote: u8,
    line: &mut u32,
    line_start: &mut usize,
) -> usize {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 1;
            if i < bytes.len() {
                if bytes[i] == b'\n' {
                    *line += 1;
                    *line_start = i + 1;
                }
                i += next_char_len(src, i);
            }
            continue;
        }
        if b == quote {
            return i + 1;
        }
        if b == b'\n' {
            *line += 1;
            *line_start = i + 1;
            i += 1;
            continue;
        }
        i += next_char_len(src, i);
    }
    bytes.len()
}

fn scan_template(src: &str, start: usize, line: &mut u32, line_start: &mut usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 1;
            if i < bytes.len() {
                if bytes[i] == b'\n' {
                    *line += 1;
                    *line_start = i + 1;
                }
                i += next_char_len(src, i);
            }
            continue;
        }
        if b == b'`' {
            return i + 1;
        }
        if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            i = skip_template_expr(src, i + 2, line, line_start);
            continue;
        }
        if b == b'\n' {
            *line += 1;
            *line_start = i + 1;
            i += 1;
            continue;
        }
        i += next_char_len(src, i);
    }
    bytes.len()
}

fn skip_template_expr(src: &str, start: usize, line: &mut u32, line_start: &mut usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut depth = 1i32;
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = scan_string(src, i, b, line, line_start);
            continue;
        }
        if b == b'`' {
            i = scan_template(src, i, line, line_start);
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += next_char_len(src, i);
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i = skip_block_comment(src, i, line, line_start);
            continue;
        }
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
        } else if b == b'\n' {
            *line += 1;
            *line_start = i + 1;
        }
        i += next_char_len(src, i);
    }
    i
}
