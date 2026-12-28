// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Visit-0 static `Profile` and per-site `Hints` synthesizer. Compiles stripped JS into Wind
//! bytecode in a fresh realm without executing it, runs a sound CFG fixpoint dataflow pass seeded
//! from `ModuleIr`, and emits Gale's `wind-profile 1` + `Hints` + `AotReport`.

use std::fmt::Write as _;

use gale::code::{self, Code, Flow, Ins, Regs};
use gale::{FnHints, Hints, proof};
use rustc_hash::{FxHashMap, FxHashSet};
use ts_aot_ir::{AotReport, FnIr, IrType, ModuleIr, ShapeDef, Tier, TypedArrayKind};
use wind::compiler::bytecode::{
    BINARY_CONST_LEFT, BinaryConstOp, ChunkBody, ExtOp, Opcode, UpvalueDesc, decode_imm8,
    decode_sbx,
};
use wind::heap::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
use wind::shape::PropertyFlags;
use wind::value::{ChunkId, ObjectId, ShapeId, Value};
use wind::vm::Vm;
use wind::vm::gale::profile::{
    R_OVERFLOW, ShapePath, Site, T_ANY, T_BOOL, T_F64, T_INT, T_NULL, T_NUM, T_OBJ, T_STR, T_UNDEF,
    Target, target_of, type_of,
};
use wind::vm::gale::{access, engine, script_key};

/// Converts a backend-agnostic `IrType` to Wind's `T_*` bitmask.
fn wind_mask(ty: &IrType) -> u16 {
    match ty {
        IrType::I32 => T_INT,
        IrType::F64 => T_NUM,
        IrType::Bool => T_BOOL,
        IrType::Str => T_STR,
        IrType::Null => T_NULL,
        IrType::Undef => T_UNDEF,
        IrType::Array(_) | IrType::TypedArray(_) | IrType::Struct(_) => T_OBJ,
        IrType::Any | IrType::Unknown => T_ANY,
    }
}

trait WindMask {
    fn wind_mask(&self) -> u16;
    fn arith_mask(&self) -> u16;
}

impl WindMask for IrType {
    fn wind_mask(&self) -> u16 {
        wind_mask(self)
    }

    fn arith_mask(&self) -> u16 {
        match self {
            IrType::I32 => T_INT,
            IrType::F64 => T_F64,
            _ => wind_mask(self),
        }
    }
}

/// Output of Visit-0 static synthesis before Gale Wasm compilation.
pub struct SynthResult {
    pub profile_text: String,
    pub hints: Hints,
    pub report: AotReport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AbsVal {
    ty: IrType,
    tier: Tier,
    /// Known global or object path (`"Math"`, `"JSON"`, or unique function name).
    sym: Option<String>,
    /// If this register holds `arr.length`, stores the register of `arr`.
    len_of: Option<usize>,
    /// If this register is a proven non-negative loop index `< arr.length`, stores `arr`'s reg.
    bounded_by: Option<usize>,
    /// Whether this register is a proven non-negative integer (`>= 0`).
    non_neg: bool,
    /// Exact Gale map `(shape_idx, meta)` when statically known.
    map: Option<(u32, u32)>,
    /// Known array/typed-array target tag (`0..=2` for dense arrays, `10..=18` for TypedArrays).
    elem_tag: Option<u32>,
}

impl Default for AbsVal {
    fn default() -> Self {
        unknown_val()
    }
}

struct ChunkInfo {
    idx: usize,
    start: u32,
    end: u32,
    hash: u64,
    name: String,
    body: ChunkBody,
    children: Vec<Vec<UpvalueDesc>>,
    atom_names: Vec<String>,
    ic_names: Vec<Option<String>>,
    is_top_level: bool,
}

struct ShapeTable {
    paths: Vec<ShapePath>,
    by_name: FxHashMap<String, (u32, u32)>,
    by_fields: FxHashMap<Vec<String>, (u32, u32)>,
}

impl ShapeTable {
    fn new(shapes: &[ShapeDef]) -> Self {
        let mut table = Self {
            paths: Vec::new(),
            by_name: FxHashMap::default(),
            by_fields: FxHashMap::default(),
        };
        let mut sorted: Vec<&ShapeDef> = shapes.iter().filter(|s| s.closed).collect();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        for spec in sorted {
            let names: Vec<String> = spec.fields.iter().map(|(k, _)| k.clone()).collect();
            let map = table.register_fields(&names);
            table.by_name.insert(spec.name.clone(), map);
        }
        table
    }

    fn register_fields(&mut self, fields: &[String]) -> (u32, u32) {
        let cap = SlabClass::for_prop_count(fields.len() as u16).inline_slots();
        self.register_fields_with_cap(fields, cap)
    }

    fn register_fields_with_cap(&mut self, fields: &[String], cap: u8) -> (u32, u32) {
        let meta = u32::from(FLAG_EXTENSIBLE)
            | (u32::from(ObjectKind::Ordinary.as_u8()) << 16)
            | (u32::from(cap) << 24);
        if fields.is_empty() {
            return (ShapeId::EMPTY.0, meta);
        }
        if let Some(&(shape_idx, _)) = self.by_fields.get(fields) {
            return (shape_idx, meta);
        }
        let shape_idx = ShapeId::FIRST_DYNAMIC + self.paths.len() as u32;
        let props = fields
            .iter()
            .map(|f| (f.clone(), PropertyFlags::DEFAULT))
            .collect();
        self.paths.push(ShapePath { root: 0, props });
        let map = (shape_idx, meta);
        self.by_fields.insert(fields.to_vec(), map);
        map
    }

    fn register_live_object(&mut self, vm: &Vm, id: ObjectId) -> Option<(u32, u32)> {
        let h = vm.heap.header(id);
        let meta = u32::from(h.flags)
            | (u32::from(h.kind.as_u8()) << 16)
            | (u32::from(h.inline_cap) << 24);
        if !h.shape.is_dynamic() {
            return Some((h.shape.0, meta));
        }
        let mut props = Vec::new();
        let mut at = h.shape;
        while at.is_dynamic() {
            let s = vm.heap.shapes.shape(at)?;
            let name = engine::shared_name(vm, s.last_atom())?;
            props.push((name, s.last_slot().flags));
            at = s.parent().unwrap_or(ShapeId::EMPTY);
        }
        props.reverse();
        let shape_idx = ShapeId::FIRST_DYNAMIC + self.paths.len() as u32;
        self.paths.push(ShapePath { root: at.0, props });
        Some((shape_idx, meta))
    }
}

/// Synthesizes a Visit-0 `wind-profile 1` text, per-site `Hints`, and `AotReport` from `ModuleIr`.
pub fn synthesize(vm: &mut Vm, module: &ModuleIr) -> Result<SynthResult, String> {
    let js = &module.js_source;
    let chunks_before = vm.chunks.len() as u32;
    engine::compile_source(vm, js).map_err(|e| format!("{e:?}"))?;
    let script = script_key(js);
    let chunks = collect_chunks(vm, chunks_before)?;
    let fn_by_name = index_fn_names(&chunks);
    let natives = resolve_natives(vm);
    let mut shapes = ShapeTable::new(&module.shapes);
    let global_maps = resolve_global_maps(vm, &mut shapes);
    let global_types = resolve_global_types(vm, &chunks, &global_maps);
    let mut report = AotReport {
        guards_eliminated: module.report.guards_eliminated,
        diagnostics: module.report.diagnostics.clone(),
        ..AotReport::default()
    };

    let mut fn_profiles = Vec::with_capacity(chunks.len());
    let mut fn_hints = Vec::with_capacity(chunks.len());
    for info in &chunks {
        let spec = module.function(&info.name);
        let ctx = FnCtx {
            info,
            spec,
            module,
            fn_by_name: &fn_by_name,
            natives: &natives,
            global_maps: &global_maps,
            global_types: &global_types,
        };
        let (sites, hints, counts) = analyze_fn(&ctx, &mut shapes);
        report.tier1_sites += counts.0;
        report.tier2_sites += counts.1;
        report.tier3_sites += counts.2;
        fn_profiles.push((info, sites));
        fn_hints.push(hints);
    }

    let profile_text = format_profile(&shapes.paths, &fn_profiles, script);
    Ok(SynthResult {
        profile_text,
        hints: Hints { fns: fn_hints },
        report,
    })
}

fn collect_chunks(vm: &mut Vm, chunks_before: u32) -> Result<Vec<ChunkInfo>, String> {
    let first_new = chunks_before + 1;
    let mut i = first_new;
    while (i as usize) <= vm.chunks.len() {
        if let Some(id) = ChunkId::new_checked(i)
            && engine::is_stub(vm, id)
        {
            engine::compile_stub(vm, id).map_err(|e| format!("{e:?}"))?;
        }
        i += 1;
    }
    let mut out = Vec::new();
    for raw in first_new..=vm.chunks.len() as u32 {
        let Some(id) = ChunkId::new_checked(raw) else {
            continue;
        };
        let Some((start, end)) = engine::place_of(vm, id) else {
            continue;
        };
        let Some(body) = vm.chunks.get(id).and_then(|c| c.as_resident()).cloned() else {
            continue;
        };
        let children: Vec<Vec<UpvalueDesc>> = body
            .child_chunks()
            .iter()
            .filter_map(|c| vm.chunks.get(*c))
            .filter_map(|c| c.as_resident())
            .map(|b| b.upvalues.clone())
            .collect();
        let hash = access::key_hash(vm, &body);
        let name = vm
            .atoms
            .resolve(body.name)
            .unwrap_or("")
            .replace(char::is_whitespace, "_");
        let atom_names = body
            .atoms()
            .iter()
            .map(|&a| vm.atoms.resolve(a).unwrap_or("").to_owned())
            .collect();
        let ic_names = (0..body.ic_len())
            .map(|i| {
                body.ic_atom(i)
                    .and_then(|a| vm.atoms.resolve(a).map(str::to_owned))
            })
            .collect();
        let idx = out.len();
        let is_top_level = name == "script";
        out.push(ChunkInfo {
            idx,
            start,
            end,
            hash,
            name,
            body,
            children,
            atom_names,
            ic_names,
            is_top_level,
        });
    }
    Ok(out)
}

/// Indexes function names that occur uniquely across chunks (skipping duplicates/shadowed names).
fn index_fn_names(chunks: &[ChunkInfo]) -> FxHashMap<String, u32> {
    let mut counts: FxHashMap<&str, usize> = FxHashMap::default();
    for c in chunks {
        if !c.name.is_empty() && !c.is_top_level {
            *counts.entry(&c.name).or_default() += 1;
        }
    }
    let mut map = FxHashMap::default();
    for c in chunks {
        if !c.name.is_empty() && !c.is_top_level && counts.get(c.name.as_str()) == Some(&1) {
            map.insert(c.name.clone(), c.idx as u32);
        }
    }
    map
}

fn resolve_natives(vm: &mut Vm) -> FxHashMap<String, u32> {
    let paths = [
        "Math.sqrt",
        "Math.floor",
        "Math.ceil",
        "Math.trunc",
        "Math.abs",
        "Math.imul",
        "Math.clz32",
        "Math.fround",
        "Math.min",
        "Math.max",
        "Math.hypot",
        "Math.round",
        "Math.pow",
        "Math.sin",
        "Math.cos",
        "Math.tan",
        "Math.asin",
        "Math.acos",
        "Math.atan",
        "Math.atan2",
        "Math.exp",
        "Math.expm1",
        "Math.log",
        "Math.log10",
        "Math.log2",
        "Math.log1p",
        "Math.cbrt",
        "Math.sinh",
        "Math.cosh",
        "Math.tanh",
        "Math.asinh",
        "Math.acosh",
        "Math.atanh",
        "String.fromCharCode",
        "String.fromCodePoint",
        "String.prototype.charCodeAt",
        "String.prototype.charAt",
        "String.prototype.slice",
        "String.prototype.indexOf",
        "String.prototype.padStart",
        "String.prototype.padEnd",
        "String.prototype.repeat",
        "String.prototype.trimStart",
        "String.prototype.trimEnd",
        "String.prototype.replaceAll",
        "String.prototype.concat",
        "Array.prototype.push",
        "Array.prototype.pop",
        "Array.prototype.shift",
        "Array.prototype.splice",
        "Array.prototype.unshift",
        "Array.prototype.sort",
        "Array.prototype.reverse",
        "Array.prototype.fill",
        "Array.prototype.toString",
        "Array.isArray",
        "Object.keys",
        "Object.values",
        "Object.entries",
        "Object.create",
        "Object.assign",
        "Object.defineProperty",
        "Object.is",
        "Object.isExtensible",
        "Object.isFrozen",
        "Object.isSealed",
        "Object.prototype.valueOf",
        "Object.prototype.toString",
        "Function.prototype.call",
        "Function.prototype.apply",
        "Map.prototype.forEach",
        "Map.prototype.set",
        "Map.prototype.delete",
        "WeakMap.prototype.get",
        "WeakMap.prototype.has",
        "WeakMap.prototype.set",
        "Set.prototype.forEach",
        "Set.prototype.has",
        "Set.prototype.add",
        "Set.prototype.delete",
        "Date.prototype.getTime",
        "Date.prototype.valueOf",
        "Date.prototype.getFullYear",
        "Date.prototype.getUTCFullYear",
        "Date.prototype.getMonth",
        "Date.prototype.getUTCMonth",
        "Date.prototype.getDate",
        "Date.prototype.getUTCDate",
        "Date.prototype.getDay",
        "Date.prototype.getUTCDay",
        "Date.prototype.getHours",
        "Date.prototype.getUTCHours",
        "Date.prototype.getMinutes",
        "Date.prototype.getUTCMinutes",
        "Date.prototype.getSeconds",
        "Date.prototype.getUTCSeconds",
        "Date.prototype.getMilliseconds",
        "Date.prototype.getUTCMilliseconds",
        "Date.prototype.getTimezoneOffset",
        "Date.prototype.setTime",
        "Date.prototype.toISOString",
        "Number.isInteger",
        "Number.isFinite",
        "Number.isNaN",
        "Number.isSafeInteger",
        "Number.parseInt",
        "Number.parseFloat",
        "Number.prototype.toString",
        "Number.prototype.valueOf",
        "Boolean.prototype.toString",
        "parseInt",
        "parseFloat",
        "isNaN",
        "isFinite",
        "encodeURI",
        "encodeURIComponent",
        "decodeURI",
        "decodeURIComponent",
        "JSON.parse",
        "JSON.stringify",
    ];
    let mut out = FxHashMap::default();
    for path in paths {
        if let Some(n) = lookup_native(vm, path) {
            out.insert(path.to_owned(), n);
        }
    }
    out
}

fn lookup_native(vm: &mut Vm, path: &str) -> Option<u32> {
    let mut parts = path.split('.');
    let first = vm.atoms.intern(parts.next()?);
    let mut cur = vm.global_binding(first).map(|b| b.value).or_else(|| {
        vm.global_object
            .and_then(|g| engine::peek_property(vm, Value::from_object(g), first))
    })?;
    for part in parts {
        let atom = vm.atoms.intern(part);
        cur = engine::peek_property(vm, cur, atom)?;
    }
    match target_of(vm, cur) {
        Target::Native(n) => Some(n),
        _ => None,
    }
}

fn resolve_global_maps(vm: &mut Vm, shapes: &mut ShapeTable) -> FxHashMap<String, (u32, u32)> {
    let mut out = FxHashMap::default();
    for name in ["Math", "JSON", "Object", "Array", "Number"] {
        let atom = vm.atoms.intern(name);
        let val = vm.global_binding(atom).map(|b| b.value).or_else(|| {
            vm.global_object
                .and_then(|g| engine::peek_property(vm, Value::from_object(g), atom))
        });
        if let Some(id) = val.and_then(Value::as_object)
            && let Some(map) = shapes.register_live_object(vm, id)
        {
            out.insert(name.to_owned(), map);
        }
    }
    out
}

/// Records the type observed for globals named in these chunks, matching Visit-1 `GetGlobalIc`.
fn resolve_global_types(
    vm: &mut Vm,
    chunks: &[ChunkInfo],
    global_maps: &FxHashMap<String, (u32, u32)>,
) -> FxHashMap<String, u16> {
    let mut out = FxHashMap::default();
    for name in global_maps.keys() {
        out.insert(name.clone(), T_OBJ);
    }
    let mut names: FxHashSet<&str> = FxHashSet::default();
    for info in chunks {
        for name in &info.atom_names {
            if !name.is_empty() {
                names.insert(name.as_str());
            }
        }
    }
    for name in names {
        if out.contains_key(name) {
            continue;
        }
        let atom = vm.atoms.intern(name);
        let bound = vm
            .global_binding(atom)
            .filter(|b| b.defined && !b.value.is_empty())
            .map(|b| b.value);
        let value = bound.or_else(|| {
            vm.global_object
                .and_then(|g| engine::peek_property(vm, Value::from_object(g), atom))
        });
        if let Some(value) = value
            && !value.is_empty()
        {
            let mask = type_of(value);
            if mask != 0 {
                out.insert(name.to_owned(), mask);
            }
        }
    }
    out
}

struct FnCtx<'a> {
    info: &'a ChunkInfo,
    spec: Option<&'a FnIr>,
    module: &'a ModuleIr,
    fn_by_name: &'a FxHashMap<String, u32>,
    natives: &'a FxHashMap<String, u32>,
    global_maps: &'a FxHashMap<String, (u32, u32)>,
    global_types: &'a FxHashMap<String, u16>,
}

impl FnCtx<'_> {
    /// Whether this function is a soundly-typed internal TS function (`!exported && !unsafe`).
    fn is_typed_ts(&self) -> bool {
        !self.info.is_top_level
            && self
                .spec
                .is_some_and(|s| !s.exported && !s.has_unsafe_boundary)
    }

    fn is_closed_struct(&self, ty: &IrType) -> bool {
        matches!(ty, IrType::Struct(name) if self.module.shape(name).is_some_and(|s| s.closed))
    }
}

fn build_blocks(code: &Code) -> Vec<(usize, Vec<Ins>)> {
    let starts: FxHashSet<usize> = code.order.iter().copied().collect();
    let mut blocks = Vec::with_capacity(code.order.len());
    for &start in &code.order {
        let mut list = Vec::new();
        let mut pc = start;
        while let Some(&ins) = code.ins.get(&pc) {
            list.push(ins);
            if ins.flow() != Flow::Next || starts.contains(&ins.next) {
                break;
            }
            pc = ins.next;
        }
        blocks.push((start, list));
    }
    blocks
}

fn loop_blocks(code: &Code) -> FxHashSet<usize> {
    let mut in_loop = FxHashSet::default();
    for (&header, lp) in &code.loops {
        let Some(&hr) = code.rank.get(&header) else {
            continue;
        };
        for (&b, &r) in &code.rank {
            if r >= hr && r <= lp.last {
                in_loop.insert(b);
            }
        }
    }
    in_loop
}

fn analyze_fn(
    ctx: &FnCtx<'_>,
    shapes: &mut ShapeTable,
) -> (FxHashMap<u32, Site>, FnHints, (usize, usize, usize)) {
    let body = &ctx.info.body;
    let Ok(code) = code::analyze(body, &ctx.info.children) else {
        return (FxHashMap::default(), FnHints::default(), (0, 0, 0));
    };
    let blocks = build_blocks(&code);
    let in_loop_blocks = loop_blocks(&code);
    let max_regs = usize::from(body.max_regs).max(usize::from(body.param_count) + 2);
    let mut entry_regs = vec![unknown_val(); max_regs];
    let mut param_types = Vec::new();
    let allow_tier1_params = ctx.is_typed_ts() && ctx.spec.is_some_and(|s| !s.params.is_empty());

    if let Some(spec) = ctx.spec {
        seed_params(
            spec,
            allow_tier1_params,
            code.captured,
            shapes,
            &mut entry_regs,
            &mut param_types,
        );
    }

    let mut in_states: FxHashMap<usize, Vec<AbsVal>> = FxHashMap::default();
    in_states.insert(0, entry_regs);

    // Forward CFG fixpoint over RPO blocks (bounded + widening for guaranteed convergence).
    for round in 0..8 {
        let widen = round >= 6;
        let mut changed = false;
        for (start, list) in &blocks {
            let Some(mut regs) = in_states.get(start).cloned() else {
                continue;
            };
            let mut obj_fields: FxHashMap<usize, (u8, Vec<String>)> = FxHashMap::default();
            for &ins in list {
                let mut site = Site::default();
                let mut flags = 0u16;
                step_ins(
                    ctx,
                    ins,
                    code.captured,
                    &mut regs,
                    &mut obj_fields,
                    shapes,
                    &mut site,
                    &mut flags,
                );
            }
            if let Some(&last) = list.last() {
                propagate_succs(&code, last, &regs, widen, &mut in_states, &mut changed);
            }
        }
        if !changed {
            break;
        }
    }

    let mut sites: FxHashMap<u32, Site> = FxHashMap::default();
    let mut hints_sites: FxHashMap<u32, u16> = FxHashMap::default();
    let mut counts = (0usize, 0usize, 0usize);
    for (start, list) in &blocks {
        let Some(mut regs) = in_states.get(start).cloned() else {
            continue;
        };
        let in_loop = in_loop_blocks.contains(start);
        let mut obj_fields: FxHashMap<usize, (u8, Vec<String>)> = FxHashMap::default();
        for &ins in list {
            let mut site = Site {
                n: if in_loop { 1000 } else { 100 },
                ..Site::default()
            };
            let mut proof_flags = 0u16;
            step_ins(
                ctx,
                ins,
                code.captured,
                &mut regs,
                &mut obj_fields,
                shapes,
                &mut site,
                &mut proof_flags,
            );
            sites.insert(ins.pc as u32, site);
            if proof_flags != 0 {
                hints_sites.insert(ins.pc as u32, proof_flags);
                counts.0 += 1;
            } else if ctx.spec.is_some() {
                counts.1 += 1;
            } else {
                counts.2 += 1;
            }
        }
    }

    (
        sites,
        FnHints {
            param_types,
            sites: hints_sites,
        },
        counts,
    )
}

fn propagate_succs(
    code: &Code,
    last: Ins,
    regs: &[AbsVal],
    widen: bool,
    in_states: &mut FxHashMap<usize, Vec<AbsVal>>,
    changed: &mut bool,
) {
    match last.flow() {
        Flow::Next => join_block(in_states, last.next, regs, widen, changed),
        Flow::Jump => join_block(in_states, last.to, regs, widen, changed),
        Flow::Branch => {
            join_block(in_states, last.to, regs, widen, changed);
            let mut ft = regs.to_vec();
            if last.op == Opcode::LtJmpFalse && !code.captured.has(last.a) {
                let l = get_reg(regs, last.a);
                let r = get_reg(regs, last.b);
                if l.ty == IrType::I32
                    && l.non_neg
                    && r.len_of.is_some()
                    && let Some(slot) = ft.get_mut(last.a)
                {
                    slot.bounded_by = r.len_of;
                }
            }
            join_block(in_states, last.next, &ft, widen, changed);
        }
        Flow::Table => {
            if let Some(targets) = code.tables.get(&last.pc) {
                for &t in targets {
                    join_block(in_states, t, regs, widen, changed);
                }
            }
        }
        Flow::Stop | Flow::Unknown => {}
    }
}

fn join_block(
    in_states: &mut FxHashMap<usize, Vec<AbsVal>>,
    target: usize,
    incoming: &[AbsVal],
    widen: bool,
    changed: &mut bool,
) {
    let Some(existing) = in_states.get_mut(&target) else {
        in_states.insert(target, incoming.to_vec());
        *changed = true;
        return;
    };
    for (cur, inc) in existing.iter_mut().zip(incoming) {
        let joined = if widen && *cur != *inc {
            unknown_val()
        } else {
            join_val(cur, inc)
        };
        if *cur != joined {
            *cur = joined;
            *changed = true;
        }
    }
}

fn join_val(a: &AbsVal, b: &AbsVal) -> AbsVal {
    if a == b {
        return a.clone();
    }
    let (ty, tier) = if a.ty == b.ty {
        (a.ty.clone(), a.tier.max(b.tier))
    } else if is_numeric(&a.ty) && is_numeric(&b.ty) {
        (IrType::F64, a.tier.max(b.tier))
    } else {
        (IrType::Any, Tier::Tier3Dynamic)
    };
    AbsVal {
        ty,
        tier,
        sym: (a.sym == b.sym).then(|| a.sym.clone()).flatten(),
        len_of: (a.len_of == b.len_of).then_some(a.len_of).flatten(),
        bounded_by: (a.bounded_by == b.bounded_by)
            .then_some(a.bounded_by)
            .flatten(),
        non_neg: a.non_neg && b.non_neg,
        map: (a.map == b.map).then_some(a.map).flatten(),
        elem_tag: (a.elem_tag == b.elem_tag).then_some(a.elem_tag).flatten(),
    }
}

fn seed_params(
    spec: &FnIr,
    allow_tier1_params: bool,
    captured: Regs,
    shapes: &ShapeTable,
    regs: &mut [AbsVal],
    param_types: &mut Vec<u16>,
) {
    if allow_tier1_params {
        param_types.push(0);
    }
    for (idx, (_, ty, tier)) in spec.params.iter().enumerate() {
        let reg = idx + 1;
        if reg >= regs.len() {
            break;
        }
        if captured.has(reg) {
            if allow_tier1_params {
                param_types.push(0);
            }
            continue;
        }
        let eff_tier = if allow_tier1_params && ty.is_known() && *tier == Tier::Tier1Proven {
            Tier::Tier1Proven
        } else {
            *tier
        };
        let (map, elem_tag) = map_for_type(ty, shapes);
        regs[reg] = AbsVal {
            ty: ty.clone(),
            tier: eff_tier,
            sym: None,
            len_of: None,
            bounded_by: None,
            non_neg: false,
            map,
            elem_tag,
        };
        if allow_tier1_params {
            let mask = if eff_tier == Tier::Tier1Proven && ty.is_known() {
                wind_mask(ty)
            } else {
                0
            };
            param_types.push(mask);
        }
    }
}

fn map_for_type(ty: &IrType, shapes: &ShapeTable) -> (Option<(u32, u32)>, Option<u32>) {
    match ty {
        IrType::TypedArray(kind) => {
            let meta =
                u32::from(FLAG_EXTENSIBLE) | (u32::from(ObjectKind::TypedArray.as_u8()) << 16);
            (Some((ShapeId::EMPTY.0, meta)), Some(10 + *kind as u32))
        }
        IrType::Array(elem) => {
            let meta = u32::from(FLAG_EXTENSIBLE) | (u32::from(ObjectKind::Array.as_u8()) << 16);
            let tag = match elem.as_ref() {
                IrType::I32 => 0,
                IrType::F64 => 1,
                _ => 2,
            };
            (Some((ShapeId::DENSE_ARRAY.0, meta)), Some(tag))
        }
        IrType::Struct(name) => (shapes.by_name.get(name).copied(), None),
        _ => (None, None),
    }
}

fn clobber_call_window(
    ins: Ins,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
) {
    if let Some(a) = ins.clobbers_above() {
        for slot in regs.iter_mut().skip(a + 1) {
            *slot = unknown_val();
        }
        obj_fields.retain(|&k, _| k <= a);
    }
}

fn invalidate_heap_assumptions(
    ctx: &FnCtx<'_>,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
) {
    obj_fields.clear();
    let immutable_len: Vec<bool> = regs
        .iter()
        .map(|v| matches!(v.ty, IrType::TypedArray(_) | IrType::Str))
        .collect();
    for v in regs.iter_mut() {
        let keep_immutable = matches!(v.ty, IrType::TypedArray(_)) || ctx.is_closed_struct(&v.ty);
        if !keep_immutable {
            if matches!(v.ty, IrType::Array(_)) {
                // Keep speculative Profile map/elem_tag for dense arrays, but never Tier1 proofs.
                v.tier = v.tier.max(Tier::Tier2Guarded);
            } else {
                v.map = None;
                v.elem_tag = None;
            }
        }
        if let Some(arr) = v.bounded_by
            && !immutable_len.get(arr).copied().unwrap_or(false)
        {
            v.bounded_by = None;
        }
    }
}

fn clobber_unhandled(
    ins: Ins,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
) {
    match ins.operands() {
        Some((_, defs)) => {
            for r in defs {
                if let Some(slot) = regs.get_mut(r) {
                    *slot = unknown_val();
                }
                obj_fields.remove(&r);
            }
        }
        None => {
            for slot in regs.iter_mut() {
                *slot = unknown_val();
            }
            obj_fields.clear();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn step_ins(
    ctx: &FnCtx<'_>,
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    shapes: &mut ShapeTable,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    match ins.op {
        Opcode::Mov => {
            let v = get_reg(regs, ins.bx);
            set_reg_safe(regs, captured, obj_fields, ins.a, v);
        }
        Opcode::LoadSmi => {
            let mut v = proven_val(IrType::I32);
            v.non_neg = decode_sbx(ins.word) >= 0;
            set_reg_safe(regs, captured, obj_fields, ins.a, v);
        }
        Opcode::LoadConst => {
            let val = ctx
                .info
                .body
                .consts
                .get(ins.bx)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            set_reg_safe(regs, captured, obj_fields, ins.a, abs_from_const(val));
        }
        Opcode::LoadPrim => {
            let val = match ins.bx {
                0 => proven_val(IrType::Undef),
                1 => proven_val(IrType::Null),
                2 | 3 => proven_val(IrType::Bool),
                _ => unknown_val(),
            };
            set_reg_safe(regs, captured, obj_fields, ins.a, val);
        }
        Opcode::LoadPrims => {
            let val = if ins.c == 0 {
                proven_val(IrType::Undef)
            } else {
                unknown_val()
            };
            for r in ins.a..ins.a + ins.b {
                set_reg_safe(regs, captured, obj_fields, r, val.clone());
            }
        }
        Opcode::Add | Opcode::Sub | Opcode::Mul | Opcode::Div | Opcode::Mod => {
            step_arith(ins, captured, regs, obj_fields, site, proof_flags);
        }
        Opcode::BinaryConst => {
            step_binary_const(ctx, ins, captured, regs, obj_fields, site, proof_flags);
        }
        Opcode::AddIntImm
        | Opcode::UpdateNumeric
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp
        | Opcode::MulImm => {
            step_arith_imm(ins, captured, regs, obj_fields, site, proof_flags);
        }
        Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr => {
            step_bit_regs(ins, captured, regs, obj_fields, site, proof_flags);
        }
        Opcode::BitAndImm
        | Opcode::BitOrImm
        | Opcode::BitXorImm
        | Opcode::ShlImm
        | Opcode::ShrImm
        | Opcode::UshrImm => {
            step_bit_imm(ins, captured, regs, obj_fields, site, proof_flags);
        }
        Opcode::Neg => {
            let v = get_reg(regs, ins.bx);
            site.a = v.ty.arith_mask();
            if v.tier == Tier::Tier1Proven && is_numeric(&v.ty) {
                *proof_flags |= proof::TYPE;
            }
            let out = if v.ty == IrType::I32 {
                val_with(IrType::I32, Tier::Tier2Guarded)
            } else if is_numeric(&v.ty) {
                val_with(IrType::F64, v.tier)
            } else {
                unknown_val()
            };
            set_reg_safe(regs, captured, obj_fields, ins.a, out);
        }
        Opcode::Not => {
            site.a = get_reg(regs, ins.bx).ty.wind_mask();
            set_reg_safe(regs, captured, obj_fields, ins.a, proven_val(IrType::Bool));
        }
        Opcode::Lt | Opcode::Le | Opcode::StrictEq => {
            let (l, r) = (get_reg(regs, ins.b), get_reg(regs, ins.c));
            site.a = l.ty.arith_mask();
            site.b = r.ty.arith_mask();
            if l.tier == Tier::Tier1Proven
                && r.tier == Tier::Tier1Proven
                && l.ty.is_known()
                && r.ty.is_known()
            {
                *proof_flags |= proof::TYPE;
            }
            set_reg_safe(regs, captured, obj_fields, ins.a, proven_val(IrType::Bool));
        }
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse | Opcode::CmpJmp => {
            step_cmp_jmp(ins, regs, site, proof_flags);
        }
        Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::CmpImmJmp
        | Opcode::CmpConstJmp
        | Opcode::CmpPrimJmp
        | Opcode::JmpIfFalse
        | Opcode::JmpIfTrue => {
            let v = get_reg(regs, ins.a);
            site.a = v.ty.arith_mask();
            if v.tier == Tier::Tier1Proven && v.ty.is_known() {
                *proof_flags |= proof::TYPE;
            }
        }
        Opcode::NewObject => {
            let class = (ins.bx >> 14) as u8;
            let cap = SlabClass::from_u8(class)
                .unwrap_or(SlabClass::Class0)
                .inline_slots();
            let map = shapes.register_fields_with_cap(&[], cap);
            obj_fields.insert(ins.a, (cap, Vec::new()));
            let mut val = val_with(IrType::Any, Tier::Tier2Guarded);
            val.map = Some(map);
            set_reg_raw(regs, captured, ins.a, val);
        }
        Opcode::DefinePropIc => {
            step_define_prop(ctx, ins, regs, obj_fields, shapes, site);
        }
        Opcode::GetPropIc => {
            step_get_prop(
                ctx,
                ins,
                captured,
                regs,
                obj_fields,
                shapes,
                site,
                proof_flags,
            );
        }
        Opcode::SetPropIc => {
            step_set_prop(ctx, ins, regs, obj_fields, site, proof_flags);
        }
        Opcode::GetElem | Opcode::GetElemRef | Opcode::GetElemAt => {
            step_get_elem(ins, captured, regs, obj_fields, shapes, site, proof_flags);
        }
        Opcode::SetElem | Opcode::SetElemAt => {
            step_set_elem(ins, regs, obj_fields, site, proof_flags);
        }
        Opcode::GetGlobalIc => {
            step_get_global(ctx, ins, captured, regs, obj_fields, site);
        }
        Opcode::Call => {
            step_call(
                ctx,
                ins,
                captured,
                regs,
                obj_fields,
                shapes,
                site,
                proof_flags,
            );
        }
        Opcode::CallMethodIc => {
            step_call_method(
                ctx,
                ins,
                captured,
                regs,
                obj_fields,
                shapes,
                site,
                proof_flags,
            );
        }
        Opcode::Construct => {
            step_construct(ctx, ins, captured, regs, obj_fields, shapes, site);
        }
        Opcode::Return => {
            site.a = get_reg(regs, ins.a).ty.arith_mask();
        }
        Opcode::Ext => {
            step_ext(ctx, ins, captured, regs, obj_fields, site, proof_flags);
        }
        _ => {
            clobber_call_window(ins, regs, obj_fields);
            clobber_unhandled(ins, regs, obj_fields);
        }
    }
}

fn step_arith(
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let (l, r) = (get_reg(regs, ins.b), get_reg(regs, ins.c));
    let both_int = l.ty == IrType::I32 && r.ty == IrType::I32 && ins.op != Opcode::Div;
    let both_num = is_numeric(&l.ty) && is_numeric(&r.ty);
    if both_int {
        site.a = T_INT;
        site.b = T_INT;
        if l.tier == Tier::Tier1Proven && r.tier == Tier::Tier1Proven {
            *proof_flags |= proof::TYPE;
        }
        // Keep speculative `I32` for Profile masks, but drop to Tier2Guarded so downstream keeps
        // its overflow/tag guard unless `NO_OVERFLOW` is proven.
        set_reg_safe(
            regs,
            captured,
            obj_fields,
            ins.a,
            val_with(IrType::I32, Tier::Tier2Guarded),
        );
    } else if both_num {
        site.a = T_F64;
        site.b = T_F64;
        site.r |= R_OVERFLOW;
        if l.tier == Tier::Tier1Proven && r.tier == Tier::Tier1Proven {
            *proof_flags |= proof::TYPE;
        }
        let tier = l.tier.max(r.tier);
        set_reg_safe(
            regs,
            captured,
            obj_fields,
            ins.a,
            val_with(IrType::F64, tier),
        );
    } else if ins.op == Opcode::Add && (l.ty == IrType::Str || r.ty == IrType::Str) {
        site.a = l.ty.wind_mask();
        site.b = r.ty.wind_mask();
        set_reg_safe(
            regs,
            captured,
            obj_fields,
            ins.a,
            val_with(IrType::Str, Tier::Tier2Guarded),
        );
    } else {
        site.a = l.ty.wind_mask();
        site.b = r.ty.wind_mask();
        set_reg_safe(regs, captured, obj_fields, ins.a, unknown_val());
    }
}

#[allow(clippy::too_many_arguments)]
fn step_binary_const(
    ctx: &FnCtx<'_>,
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let k = ctx
        .info
        .body
        .consts
        .get(usize::from(ins.payload as u16))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let k_abs = abs_from_const(k);
    let r_abs = get_reg(regs, ins.b);
    let left_const = (ins.c as u8 & BINARY_CONST_LEFT) != 0;
    let (l, r) = if left_const {
        (&k_abs, &r_abs)
    } else {
        (&r_abs, &k_abs)
    };
    let op = BinaryConstOp::from_u8(ins.c as u8 & !BINARY_CONST_LEFT);
    let is_cmp = matches!(
        op,
        Some(
            BinaryConstOp::StrictEq
                | BinaryConstOp::StrictNotEq
                | BinaryConstOp::Eq
                | BinaryConstOp::NotEq
                | BinaryConstOp::Lt
                | BinaryConstOp::Le
                | BinaryConstOp::Gt
                | BinaryConstOp::Ge
        )
    );
    let is_i32_bit = matches!(
        op,
        Some(
            BinaryConstOp::BitAnd
                | BinaryConstOp::BitOr
                | BinaryConstOp::BitXor
                | BinaryConstOp::Shl
                | BinaryConstOp::Shr
        )
    );
    let is_ushr = matches!(op, Some(BinaryConstOp::Ushr));
    let both_int = l.ty == IrType::I32 && r.ty == IrType::I32 && op != Some(BinaryConstOp::Div);
    let both_num = is_numeric(&l.ty) && is_numeric(&r.ty);
    if both_int {
        site.a = T_INT;
        site.b = T_INT;
    } else if both_num {
        site.a = T_F64;
        site.b = T_F64;
        if !is_cmp && !is_i32_bit && !is_ushr {
            site.r |= R_OVERFLOW;
        }
    } else {
        site.a = l.ty.wind_mask();
        site.b = r.ty.wind_mask();
    }
    if l.tier == Tier::Tier1Proven && r.tier == Tier::Tier1Proven && both_num {
        *proof_flags |= proof::TYPE;
        if both_int && binary_const_no_overflow(op, left_const, k, l, r) {
            *proof_flags |= proof::NO_OVERFLOW;
        }
    }
    let out = if is_cmp {
        proven_val(IrType::Bool)
    } else if is_i32_bit {
        let tier = if both_num {
            l.tier.max(r.tier)
        } else {
            Tier::Tier2Guarded
        };
        val_with(IrType::I32, tier)
    } else if both_int && !is_ushr {
        val_with(IrType::I32, Tier::Tier2Guarded)
    } else if both_num || is_ushr {
        val_with(IrType::F64, l.tier.max(r.tier))
    } else {
        unknown_val()
    };
    set_reg_safe(regs, captured, obj_fields, ins.a, out);
}

/// Whether `x op k` with constant `k` cannot overflow the integer range.
fn binary_const_no_overflow(
    op: Option<BinaryConstOp>,
    left_const: bool,
    k: Value,
    l: &AbsVal,
    r: &AbsVal,
) -> bool {
    let Some(k) = k.as_i32() else {
        return false;
    };
    match op {
        Some(BinaryConstOp::Add) => k == 0,
        Some(BinaryConstOp::Sub | BinaryConstOp::NumericSub) => !left_const && k == 0,
        Some(BinaryConstOp::Mul) => k == 1 || (k == 0 && l.non_neg && r.non_neg),
        _ => false,
    }
}

fn step_arith_imm(
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let l = get_reg(regs, ins.b);
    let is_int = l.ty == IrType::I32;
    let imm = if ins.op == Opcode::MulImm {
        ins.c as i32
    } else {
        i32::from(decode_imm8(ins.word))
    };
    site.a = if is_int { T_INT } else { l.ty.arith_mask() };
    site.b = T_INT;
    if !is_int {
        site.r |= R_OVERFLOW;
    }
    let safe_step = ins.op != Opcode::MulImm
        && imm == 1
        && is_int
        && l.tier == Tier::Tier1Proven
        && l.non_neg
        && l.bounded_by.is_some();
    let mul_one = ins.op == Opcode::MulImm && imm == 1 && is_int && l.tier == Tier::Tier1Proven;
    if l.tier == Tier::Tier1Proven && is_numeric(&l.ty) {
        *proof_flags |= proof::TYPE;
        if safe_step || mul_one {
            *proof_flags |= proof::NO_OVERFLOW;
        }
    }
    let out = if safe_step {
        let mut v = proven_val(IrType::I32);
        v.non_neg = true;
        v
    } else if is_int {
        val_with(IrType::I32, Tier::Tier2Guarded)
    } else if is_numeric(&l.ty) {
        val_with(IrType::F64, l.tier)
    } else {
        unknown_val()
    };
    set_reg_safe(regs, captured, obj_fields, ins.a, out);
}

fn step_bit_regs(
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let (l, r) = (get_reg(regs, ins.b), get_reg(regs, ins.c));
    site.a = l.ty.arith_mask();
    site.b = r.ty.arith_mask();
    let is_ushr = ins.op == Opcode::Ushr;
    if l.tier == Tier::Tier1Proven
        && r.tier == Tier::Tier1Proven
        && is_numeric(&l.ty)
        && is_numeric(&r.ty)
    {
        *proof_flags |= proof::TYPE;
        if !is_ushr {
            *proof_flags |= proof::NO_OVERFLOW;
        }
    }
    let out_ty = if is_ushr { IrType::F64 } else { IrType::I32 };
    let tier = if is_numeric(&l.ty) && is_numeric(&r.ty) {
        l.tier.max(r.tier)
    } else {
        Tier::Tier2Guarded
    };
    set_reg_safe(regs, captured, obj_fields, ins.a, val_with(out_ty, tier));
}

fn step_bit_imm(
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let l = get_reg(regs, ins.b);
    site.a = l.ty.arith_mask();
    let ushr_zero = ins.op == Opcode::UshrImm && (ins.c & 31) == 0;
    if l.tier == Tier::Tier1Proven && is_numeric(&l.ty) {
        *proof_flags |= proof::TYPE;
        if !ushr_zero {
            *proof_flags |= proof::NO_OVERFLOW;
        }
    }
    let out_ty = if ushr_zero { IrType::F64 } else { IrType::I32 };
    let tier = if is_numeric(&l.ty) {
        l.tier
    } else {
        Tier::Tier2Guarded
    };
    let mut out = val_with(out_ty, tier);
    if ins.op == Opcode::UshrImm && !ushr_zero {
        out.non_neg = true;
    }
    set_reg_safe(regs, captured, obj_fields, ins.a, out);
}

fn step_cmp_jmp(ins: Ins, regs: &[AbsVal], site: &mut Site, proof_flags: &mut u16) {
    let (l, r) = (get_reg(regs, ins.a), get_reg(regs, ins.b));
    site.a = l.ty.arith_mask();
    site.b = r.ty.arith_mask();
    if l.tier == Tier::Tier1Proven
        && r.tier == Tier::Tier1Proven
        && l.ty.is_known()
        && r.ty.is_known()
    {
        *proof_flags |= proof::TYPE;
    }
}

fn step_define_prop(
    ctx: &FnCtx<'_>,
    ins: Ins,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    shapes: &mut ShapeTable,
    site: &mut Site,
) {
    let val = get_reg(regs, ins.b);
    site.a = T_OBJ;
    site.b = val.ty.wind_mask();
    if let Some(name) = ctx.info.ic_names.get(ins.c).and_then(|n| n.as_deref())
        && let Some((cap, fields)) = obj_fields.get_mut(&ins.a)
    {
        // Gale checks the receiver's map BEFORE adding `name`, then transitions to the next shape.
        let before_map = shapes.register_fields_with_cap(fields, *cap);
        site.maps.push(before_map);
        if !fields.iter().any(|f| f == name) {
            fields.push(name.to_owned());
        }
        let after_map = shapes.register_fields_with_cap(fields, *cap);
        if let Some(slot) = regs.get_mut(ins.a) {
            slot.map = Some(after_map);
            slot.tier = Tier::Tier2Guarded;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn step_get_prop(
    ctx: &FnCtx<'_>,
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    shapes: &ShapeTable,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let recv = get_reg(regs, ins.b);
    let prop = ctx
        .info
        .ic_names
        .get(ins.c)
        .and_then(|n| n.as_deref())
        .unwrap_or("");
    site.a = recv.ty.wind_mask();
    if let Some(map) = recv.map {
        site.maps.push(map);
    }
    let closed_or_ta = matches!(recv.ty, IrType::TypedArray(_)) || ctx.is_closed_struct(&recv.ty);
    if recv.tier == Tier::Tier1Proven && recv.ty.is_known() {
        *proof_flags |= proof::TYPE;
        if closed_or_ta && recv.map.is_some() {
            *proof_flags |= proof::MAP;
        }
    }
    if let Some(sym) = &recv.sym {
        let mut out = val_with(IrType::Any, Tier::Tier2Guarded);
        out.sym = Some(format!("{sym}.{prop}"));
        set_reg_safe(regs, captured, obj_fields, ins.a, out);
        return;
    }
    if prop == "length" && matches!(recv.ty, IrType::Str | IrType::TypedArray(_)) {
        let mut out = val_with(IrType::I32, recv.tier);
        out.len_of = Some(ins.b);
        out.non_neg = true;
        set_reg_safe(regs, captured, obj_fields, ins.a, out);
        return;
    }
    if prop == "length" && matches!(recv.ty, IrType::Array(_)) {
        let mut out = val_with(IrType::I32, Tier::Tier2Guarded);
        out.non_neg = true;
        set_reg_safe(regs, captured, obj_fields, ins.a, out);
        return;
    }
    if matches!(recv.ty, IrType::Array(_))
        && matches!(
            prop,
            "push" | "pop" | "shift" | "splice" | "unshift" | "sort" | "reverse" | "fill"
        )
    {
        let mut out = val_with(IrType::Any, Tier::Tier2Guarded);
        out.sym = Some(format!("Array.prototype.{prop}"));
        set_reg_safe(regs, captured, obj_fields, ins.a, out);
        return;
    }
    if recv.ty == IrType::Str && matches!(prop, "charCodeAt" | "charAt" | "slice" | "indexOf") {
        let mut out = val_with(IrType::Any, Tier::Tier2Guarded);
        out.sym = Some(format!("String.prototype.{prop}"));
        set_reg_safe(regs, captured, obj_fields, ins.a, out);
        return;
    }
    if is_numeric(&recv.ty) && matches!(prop, "toString" | "valueOf") {
        let mut out = val_with(IrType::Any, Tier::Tier2Guarded);
        out.sym = Some(format!("Number.prototype.{prop}"));
        set_reg_safe(regs, captured, obj_fields, ins.a, out);
        return;
    }
    if recv.ty == IrType::Bool && matches!(prop, "toString" | "valueOf") {
        let mut out = val_with(IrType::Any, Tier::Tier2Guarded);
        out.sym = Some(format!("Boolean.prototype.{prop}"));
        set_reg_safe(regs, captured, obj_fields, ins.a, out);
        return;
    }
    if let IrType::Struct(shape_name) = &recv.ty
        && let Some(spec) = ctx.module.shape(shape_name)
        && let Some((_, fty)) = spec.fields.iter().find(|(k, _)| k == prop)
    {
        let (map, elem_tag) = map_for_type(fty, shapes);
        let tier = if spec.closed {
            recv.tier
        } else {
            Tier::Tier2Guarded
        };
        set_reg_safe(
            regs,
            captured,
            obj_fields,
            ins.a,
            AbsVal {
                ty: fty.clone(),
                tier,
                sym: None,
                len_of: None,
                bounded_by: None,
                non_neg: false,
                map,
                elem_tag,
            },
        );
        return;
    }
    set_reg_safe(regs, captured, obj_fields, ins.a, unknown_val());
}

fn step_set_prop(
    ctx: &FnCtx<'_>,
    ins: Ins,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let recv = get_reg(regs, ins.a);
    let val = get_reg(regs, ins.b);
    site.a = recv.ty.wind_mask();
    site.b = val.ty.wind_mask();
    if let Some(map) = recv.map {
        site.maps.push(map);
    }
    let _ = ctx.info.ic_names.get(ins.c);
    if recv.tier == Tier::Tier1Proven && recv.map.is_some() && ctx.is_closed_struct(&recv.ty) {
        *proof_flags |= proof::TYPE | proof::MAP;
    }
    invalidate_heap_assumptions(ctx, regs, obj_fields);
}

#[allow(clippy::too_many_arguments)]
fn step_get_elem(
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    shapes: &ShapeTable,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let (obj, key) = (get_reg(regs, ins.b), get_reg(regs, ins.c));
    site.a = obj.ty.wind_mask();
    site.b = if key.ty == IrType::I32 {
        T_INT
    } else {
        key.ty.wind_mask()
    };
    if let Some(map) = obj.map {
        site.maps.push(map);
    }
    if let Some(tag) = obj.elem_tag {
        site.targets.push(Target::Native(tag));
    }
    let is_ta = matches!(obj.ty, IrType::TypedArray(_));
    let proven_bounds = is_ta
        && obj.tier == Tier::Tier1Proven
        && key.tier == Tier::Tier1Proven
        && key.ty == IrType::I32
        && key.non_neg
        && key.bounded_by == Some(ins.b);
    if is_ta && obj.tier == Tier::Tier1Proven && obj.map.is_some() {
        *proof_flags |= proof::TYPE | proof::MAP | proof::ARRAY_KIND | proof::NO_HOLE;
    }
    if proven_bounds {
        *proof_flags |= proof::BOUNDS;
    }
    let out_ty = match &obj.ty {
        IrType::TypedArray(kind) => kind.elem_type(),
        IrType::Array(elem) => (**elem).clone(),
        IrType::Str => IrType::Str,
        _ => IrType::Any,
    };
    let out_tier = if proven_bounds {
        Tier::Tier1Proven
    } else if out_ty.is_known() {
        Tier::Tier2Guarded
    } else {
        Tier::Tier3Dynamic
    };
    let (map, elem_tag) = map_for_type(&out_ty, shapes);
    set_reg_safe(
        regs,
        captured,
        obj_fields,
        ins.a,
        AbsVal {
            ty: out_ty,
            tier: out_tier,
            sym: None,
            len_of: None,
            bounded_by: None,
            non_neg: false,
            map,
            elem_tag,
        },
    );
    if matches!(ins.op, Opcode::GetElemAt | Opcode::GetElemRef) {
        set_reg_safe(regs, captured, obj_fields, ins.c, unknown_val());
    }
}

fn step_set_elem(
    ins: Ins,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let (obj, key) = (get_reg(regs, ins.a), get_reg(regs, ins.b));
    site.a = obj.ty.wind_mask();
    site.b = if key.ty == IrType::I32 {
        T_INT
    } else {
        key.ty.wind_mask()
    };
    if let Some(map) = obj.map {
        site.maps.push(map);
    }
    if let Some(tag) = obj.elem_tag {
        site.targets.push(Target::Native(tag));
    }
    let is_ta = matches!(obj.ty, IrType::TypedArray(_));
    let proven_bounds = is_ta
        && obj.tier == Tier::Tier1Proven
        && key.tier == Tier::Tier1Proven
        && key.ty == IrType::I32
        && key.non_neg
        && key.bounded_by == Some(ins.a);
    if is_ta && obj.tier == Tier::Tier1Proven && obj.map.is_some() {
        *proof_flags |= proof::TYPE | proof::MAP | proof::ARRAY_KIND;
    }
    if proven_bounds {
        *proof_flags |= proof::BOUNDS;
    }
    if ins.op == Opcode::SetElemAt {
        if let Some(slot) = regs.get_mut(ins.b) {
            *slot = unknown_val();
        }
        obj_fields.remove(&ins.b);
    }
}

fn step_get_global(
    ctx: &FnCtx<'_>,
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
) {
    let name = ctx.info.atom_names.get(ins.bx).cloned().unwrap_or_default();
    if let Some(&mask) = ctx.global_types.get(&name) {
        site.a |= mask;
    }
    let mut val = val_with(
        if ctx.global_maps.contains_key(&name) {
            IrType::Struct(name.clone())
        } else {
            IrType::Any
        },
        Tier::Tier2Guarded,
    );
    val.map = ctx.global_maps.get(&name).copied();
    val.sym = (!name.is_empty()).then_some(name);
    set_reg_safe(regs, captured, obj_fields, ins.a, val);
}

#[allow(clippy::too_many_arguments)]
fn step_call(
    ctx: &FnCtx<'_>,
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    shapes: &ShapeTable,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let callee = get_reg(regs, ins.a);
    clobber_call_window(ins, regs, obj_fields);
    invalidate_heap_assumptions(ctx, regs, obj_fields);
    let Some(name) = callee.sym else {
        set_reg_safe(regs, captured, obj_fields, ins.a, unknown_val());
        return;
    };
    if let Some(&fn_idx) = ctx.fn_by_name.get(&name) {
        site.targets.push(Target::Fn(fn_idx));
        if ctx.is_typed_ts() {
            *proof_flags |= proof::CALLEE;
        }
        let ret_ty = ctx
            .module
            .function(&name)
            .map_or(IrType::Any, |f| f.ret.clone());
        let ret_tier = if ctx.is_typed_ts() && ret_ty.is_known() {
            Tier::Tier1Proven
        } else {
            Tier::Tier3Dynamic
        };
        let (map, elem_tag) = map_for_type(&ret_ty, shapes);
        set_reg_safe(
            regs,
            captured,
            obj_fields,
            ins.a,
            AbsVal {
                ty: ret_ty,
                tier: ret_tier,
                sym: None,
                len_of: None,
                bounded_by: None,
                non_neg: false,
                map,
                elem_tag,
            },
        );
        return;
    }
    if let Some(&native_id) = ctx.natives.get(&name) {
        site.targets.push(Target::Native(native_id));
        let (ret_ty, ret_tier) = builtin_return(&name);
        if ctx.is_typed_ts() && ret_tier == Tier::Tier1Proven {
            *proof_flags |= proof::CALLEE;
        }
        let eff_tier = if ctx.is_typed_ts() {
            ret_tier
        } else {
            Tier::Tier2Guarded
        };
        set_reg_safe(
            regs,
            captured,
            obj_fields,
            ins.a,
            val_with(ret_ty, eff_tier),
        );
        return;
    }
    set_reg_safe(regs, captured, obj_fields, ins.a, unknown_val());
}

#[allow(clippy::too_many_arguments)]
fn step_call_method(
    ctx: &FnCtx<'_>,
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    shapes: &ShapeTable,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let recv = get_reg(regs, ins.a + 1);
    let prop = ctx
        .info
        .ic_names
        .get(ins.c)
        .and_then(|n| n.as_deref())
        .unwrap_or("");
    clobber_call_window(ins, regs, obj_fields);
    invalidate_heap_assumptions(ctx, regs, obj_fields);
    site.a = recv.ty.wind_mask();
    if let Some(map) = recv.map {
        site.maps.push(map);
    }
    let path = if let Some(sym) = &recv.sym {
        format!("{sym}.{prop}")
    } else if recv.ty == IrType::Str {
        format!("String.prototype.{prop}")
    } else if matches!(recv.ty, IrType::Array(_)) {
        format!("Array.prototype.{prop}")
    } else if is_numeric(&recv.ty) {
        format!("Number.prototype.{prop}")
    } else if recv.ty == IrType::Bool {
        format!("Boolean.prototype.{prop}")
    } else {
        String::new()
    };
    if let Some(&native_id) = ctx.natives.get(&path) {
        site.targets.push(Target::Native(native_id));
        let (ret_ty, ret_tier) = builtin_return(&path);
        let typed_ts = ctx.is_typed_ts();
        if typed_ts
            && (ret_tier == Tier::Tier1Proven || path == "String.prototype.charCodeAt")
            && (recv.tier == Tier::Tier1Proven || recv.sym.as_deref() == Some("Math"))
        {
            *proof_flags |= proof::TYPE | proof::CALLEE;
        }
        let eff_tier = if typed_ts {
            ret_tier
        } else {
            Tier::Tier2Guarded
        };
        let (map, elem_tag) = map_for_type(&ret_ty, shapes);
        set_reg_safe(
            regs,
            captured,
            obj_fields,
            ins.a,
            AbsVal {
                ty: ret_ty,
                tier: eff_tier,
                sym: None,
                len_of: None,
                bounded_by: None,
                non_neg: false,
                map,
                elem_tag,
            },
        );
        return;
    }
    set_reg_safe(regs, captured, obj_fields, ins.a, unknown_val());
}

fn step_construct(
    ctx: &FnCtx<'_>,
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    shapes: &ShapeTable,
    site: &mut Site,
) {
    let ctor = get_reg(regs, ins.a);
    clobber_call_window(ins, regs, obj_fields);
    invalidate_heap_assumptions(ctx, regs, obj_fields);
    let _ = site;
    let Some(name) = ctor.sym else {
        set_reg_safe(regs, captured, obj_fields, ins.a, unknown_val());
        return;
    };
    if let Some(kind) = TypedArrayKind::from_name(&name) {
        let ty = IrType::TypedArray(kind);
        let (map, elem_tag) = map_for_type(&ty, shapes);
        let tier = if ctx.is_typed_ts() {
            Tier::Tier1Proven
        } else {
            Tier::Tier2Guarded
        };
        set_reg_safe(
            regs,
            captured,
            obj_fields,
            ins.a,
            AbsVal {
                ty,
                tier,
                sym: None,
                len_of: None,
                bounded_by: None,
                non_neg: false,
                map,
                elem_tag,
            },
        );
        return;
    }
    let proto_sym = match name.as_str() {
        "Map" => Some("Map.prototype"),
        "Set" => Some("Set.prototype"),
        "WeakMap" => Some("WeakMap.prototype"),
        "Date" => Some("Date.prototype"),
        _ => None,
    };
    if let Some(sym) = proto_sym {
        let mut val = val_with(IrType::Any, Tier::Tier2Guarded);
        val.sym = Some(sym.to_owned());
        set_reg_safe(regs, captured, obj_fields, ins.a, val);
        return;
    }
    set_reg_safe(regs, captured, obj_fields, ins.a, unknown_val());
}

fn step_ext(
    ctx: &FnCtx<'_>,
    ins: Ins,
    captured: Regs,
    regs: &mut [AbsVal],
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    site: &mut Site,
    proof_flags: &mut u16,
) {
    let Some(ext) = ExtOp::from_byte(ins.ext) else {
        clobber_unhandled(ins, regs, obj_fields);
        return;
    };
    let dst = ins.bx & 255;
    let lhs = (ins.payload & 255) as usize;
    let rhs = ((ins.payload >> 8) & 255) as usize;
    match ext {
        ExtOp::Eq | ExtOp::NotEq | ExtOp::StrictNotEq | ExtOp::Gt | ExtOp::Ge => {
            let (l, r) = (get_reg(regs, lhs), get_reg(regs, rhs));
            let is_eq = matches!(ext, ExtOp::Eq | ExtOp::NotEq | ExtOp::StrictNotEq);
            site.a = if is_eq && l.ty == IrType::F64 {
                T_INT
            } else {
                l.ty.arith_mask()
            };
            site.b = if is_eq && r.ty == IrType::F64 {
                T_INT
            } else {
                r.ty.arith_mask()
            };
            if l.tier == Tier::Tier1Proven
                && r.tier == Tier::Tier1Proven
                && l.ty.is_known()
                && r.ty.is_known()
                && !is_eq
            {
                *proof_flags |= proof::TYPE;
            }
            set_reg_safe(regs, captured, obj_fields, dst, proven_val(IrType::Bool));
        }
        ExtOp::Pow => {
            let (l, r) = (get_reg(regs, lhs), get_reg(regs, rhs));
            site.a = l.ty.arith_mask();
            site.b = r.ty.arith_mask();
            if l.tier == Tier::Tier1Proven
                && r.tier == Tier::Tier1Proven
                && is_numeric(&l.ty)
                && is_numeric(&r.ty)
            {
                *proof_flags |= proof::TYPE;
            }
            let out_tier = if is_numeric(&l.ty) && is_numeric(&r.ty) {
                l.tier.max(r.tier)
            } else {
                Tier::Tier3Dynamic
            };
            set_reg_safe(
                regs,
                captured,
                obj_fields,
                dst,
                val_with(IrType::F64, out_tier),
            );
        }
        ExtOp::BitNot => {
            let l = get_reg(regs, lhs);
            site.a = l.ty.arith_mask();
            if l.tier == Tier::Tier1Proven && is_numeric(&l.ty) {
                *proof_flags |= proof::TYPE | proof::NO_OVERFLOW;
            }
            let tier = if is_numeric(&l.ty) {
                l.tier
            } else {
                Tier::Tier2Guarded
            };
            set_reg_safe(regs, captured, obj_fields, dst, val_with(IrType::I32, tier));
        }
        ExtOp::Pos => {
            let l = get_reg(regs, lhs);
            site.a = l.ty.arith_mask();
            if l.tier == Tier::Tier1Proven && is_numeric(&l.ty) {
                *proof_flags |= proof::TYPE;
            }
            let tier = if is_numeric(&l.ty) {
                l.tier
            } else {
                Tier::Tier3Dynamic
            };
            set_reg_safe(regs, captured, obj_fields, dst, val_with(IrType::F64, tier));
        }
        ExtOp::NewArray => {
            let ty = IrType::Array(Box::new(IrType::Any));
            set_reg_safe(
                regs,
                captured,
                obj_fields,
                dst,
                val_with(ty, Tier::Tier2Guarded),
            );
        }
        _ => {
            if matches!(
                ext,
                ExtOp::CallSpread
                    | ExtOp::ConstructSpread
                    | ExtOp::CallDirectEval
                    | ExtOp::DeleteProp
                    | ExtOp::DeleteElem
                    | ExtOp::SetProto
                    | ExtOp::SetGlobalIc
            ) {
                invalidate_heap_assumptions(ctx, regs, obj_fields);
            }
            clobber_unhandled(ins, regs, obj_fields);
        }
    }
}

fn builtin_return(path: &str) -> (IrType, Tier) {
    match path {
        "Math.imul" | "Math.clz32" | "String.prototype.indexOf" => (IrType::I32, Tier::Tier1Proven),
        "String.prototype.charCodeAt" | "Array.prototype.push" | "Array.prototype.unshift" => {
            (IrType::I32, Tier::Tier2Guarded)
        }
        "Math.sqrt" | "Math.floor" | "Math.ceil" | "Math.trunc" | "Math.abs" | "Math.min"
        | "Math.max" | "Math.round" | "Math.fround" | "Math.hypot" | "Math.pow" | "Math.sin"
        | "Math.cos" | "Math.tan" | "Math.asin" | "Math.acos" | "Math.atan" | "Math.atan2"
        | "Math.exp" | "Math.expm1" | "Math.log" | "Math.log10" | "Math.log2" | "Math.log1p"
        | "Math.cbrt" | "Math.sinh" | "Math.cosh" | "Math.tanh" | "Math.asinh" | "Math.acosh"
        | "Math.atanh" => (IrType::F64, Tier::Tier1Proven),
        "String.prototype.charAt" | "String.prototype.slice" => (IrType::Str, Tier::Tier1Proven),
        "String.fromCharCode"
        | "String.fromCodePoint"
        | "String.prototype.padStart"
        | "String.prototype.padEnd"
        | "String.prototype.repeat"
        | "String.prototype.trimStart"
        | "String.prototype.trimEnd"
        | "String.prototype.replaceAll"
        | "String.prototype.concat"
        | "Number.prototype.toString"
        | "Boolean.prototype.toString"
        | "Object.prototype.toString"
        | "Array.prototype.toString"
        | "encodeURI"
        | "encodeURIComponent"
        | "decodeURI"
        | "decodeURIComponent"
        | "Date.prototype.toISOString" => (IrType::Str, Tier::Tier2Guarded),
        "Date.prototype.getTime"
        | "Date.prototype.valueOf"
        | "Date.prototype.getFullYear"
        | "Date.prototype.getUTCFullYear"
        | "Date.prototype.getMonth"
        | "Date.prototype.getUTCMonth"
        | "Date.prototype.getDate"
        | "Date.prototype.getUTCDate"
        | "Date.prototype.getDay"
        | "Date.prototype.getUTCDay"
        | "Date.prototype.getHours"
        | "Date.prototype.getUTCHours"
        | "Date.prototype.getMinutes"
        | "Date.prototype.getUTCMinutes"
        | "Date.prototype.getSeconds"
        | "Date.prototype.getUTCSeconds"
        | "Date.prototype.getMilliseconds"
        | "Date.prototype.getUTCMilliseconds"
        | "Date.prototype.getTimezoneOffset"
        | "Date.prototype.setTime"
        | "Number.parseInt"
        | "Number.parseFloat"
        | "parseInt"
        | "parseFloat"
        | "Number.prototype.valueOf" => (IrType::F64, Tier::Tier2Guarded),
        "Array.isArray"
        | "Number.isFinite"
        | "Number.isInteger"
        | "Number.isNaN"
        | "Number.isSafeInteger"
        | "isFinite"
        | "isNaN"
        | "Object.is"
        | "Object.isExtensible"
        | "Object.isFrozen"
        | "Object.isSealed"
        | "Map.prototype.delete"
        | "WeakMap.prototype.has"
        | "Set.prototype.has"
        | "Set.prototype.delete" => (IrType::Bool, Tier::Tier2Guarded),
        "Object.keys" | "Object.values" | "Object.entries" => {
            (IrType::Array(Box::new(IrType::Any)), Tier::Tier2Guarded)
        }
        "Object.create"
        | "Object.assign"
        | "Object.defineProperty"
        | "Object.prototype.valueOf"
        | "Function.prototype.call"
        | "Function.prototype.apply"
        | "Array.prototype.shift"
        | "Array.prototype.splice"
        | "Array.prototype.sort"
        | "Array.prototype.reverse"
        | "Array.prototype.fill"
        | "Map.prototype.forEach"
        | "Map.prototype.set"
        | "WeakMap.prototype.get"
        | "WeakMap.prototype.set"
        | "Set.prototype.forEach"
        | "Set.prototype.add" => (IrType::Any, Tier::Tier2Guarded),
        "JSON.parse" | "JSON.stringify" => (IrType::Any, Tier::Tier2Guarded),
        _ => (IrType::Any, Tier::Tier3Dynamic),
    }
}

fn abs_from_const(val: Value) -> AbsVal {
    if val.is_i32() {
        let mut v = proven_val(IrType::I32);
        v.non_neg = val.as_i32().is_some_and(|n| n >= 0);
        v
    } else if val.is_f64() {
        proven_val(IrType::F64)
    } else if val.is_string() {
        proven_val(IrType::Str)
    } else if val.is_bool() {
        proven_val(IrType::Bool)
    } else if val.is_null() {
        proven_val(IrType::Null)
    } else if val.is_undefined() {
        proven_val(IrType::Undef)
    } else {
        unknown_val()
    }
}

fn unknown_val() -> AbsVal {
    val_with(IrType::Any, Tier::Tier3Dynamic)
}

fn proven_val(ty: IrType) -> AbsVal {
    val_with(ty, Tier::Tier1Proven)
}

fn val_with(ty: IrType, tier: Tier) -> AbsVal {
    AbsVal {
        ty,
        tier,
        sym: None,
        len_of: None,
        bounded_by: None,
        non_neg: false,
        map: None,
        elem_tag: None,
    }
}

fn is_numeric(ty: &IrType) -> bool {
    matches!(ty, IrType::I32 | IrType::F64)
}

fn get_reg(regs: &[AbsVal], idx: usize) -> AbsVal {
    regs.get(idx).cloned().unwrap_or_default()
}

fn set_reg_raw(regs: &mut [AbsVal], captured: Regs, idx: usize, val: AbsVal) {
    if let Some(slot) = regs.get_mut(idx) {
        *slot = if captured.has(idx) {
            unknown_val()
        } else {
            val
        };
    }
}

fn set_reg_safe(
    regs: &mut [AbsVal],
    captured: Regs,
    obj_fields: &mut FxHashMap<usize, (u8, Vec<String>)>,
    idx: usize,
    val: AbsVal,
) {
    obj_fields.remove(&idx);
    set_reg_raw(regs, captured, idx, val);
}

fn format_profile(
    shapes: &[ShapePath],
    fns: &[(&ChunkInfo, FxHashMap<u32, Site>)],
    script: u64,
) -> String {
    let mut out = String::from("wind-profile 1\n");
    for s in shapes {
        let _ = write!(out, "S {}", s.root);
        for (name, flags) in &s.props {
            let _ = write!(out, " {}={}", escape_name(name), flags.0);
        }
        out.push('\n');
    }
    for (info, sites) in fns {
        let name = if info.name.is_empty() {
            "-"
        } else {
            &info.name
        };
        let entries = if info.is_top_level { 1 } else { 1000 };
        let weight = if info.is_top_level { 10_000 } else { 100_000 };
        let _ = writeln!(
            out,
            "F {} {} {:x} {:x} {} {} 0 0 {}",
            info.start, info.end, info.hash, script, entries, weight, name
        );
        let mut pcs: Vec<u32> = sites.keys().copied().collect();
        pcs.sort_unstable();
        for pc in pcs {
            let s = &sites[&pc];
            let _ = write!(out, "{pc} {} {} {} {}", s.n, s.a, s.b, s.r);
            for &(shape, meta) in &s.maps {
                let _ = write!(out, " m{shape}:{meta:x}");
            }
            for &t in &s.targets {
                match t {
                    Target::Fn(n) => {
                        let _ = write!(out, " tf{n}");
                    }
                    Target::Native(n) => {
                        let _ = write!(out, " tn{n}");
                    }
                    Target::Other => out.push_str(" tx"),
                }
            }
            out.push('\n');
        }
    }
    out
}

fn escape_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_whitespace() || c == '%' || c == '=' {
            let _ = write!(out, "%{:x};", c as u32);
        } else {
            out.push(c);
        }
    }
    out
}

#[allow(dead_code)]
const _UNUSED_MASKS: (u16, u16, u16, u16, u16, u16, u16) =
    (T_ANY, T_BOOL, T_NULL, T_NUM, T_STR, T_UNDEF, T_OBJ);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_wave_85_visit0_native_paths() {
        let any_paths = [
            "Array.prototype.shift",
            "Array.prototype.splice",
            "Array.prototype.sort",
            "Array.prototype.reverse",
            "Array.prototype.fill",
            "Object.assign",
            "Object.prototype.valueOf",
            "Function.prototype.call",
            "Function.prototype.apply",
            "Map.prototype.forEach",
            "Map.prototype.set",
            "WeakMap.prototype.get",
            "WeakMap.prototype.set",
            "Set.prototype.forEach",
            "Set.prototype.add",
            "JSON.parse",
            "JSON.stringify",
        ];
        let bool_paths = [
            "Array.isArray",
            "Object.is",
            "Object.isExtensible",
            "Object.isFrozen",
            "Object.isSealed",
            "Map.prototype.delete",
            "WeakMap.prototype.has",
            "Set.prototype.has",
            "Set.prototype.delete",
            "Number.isFinite",
            "Number.isInteger",
            "Number.isNaN",
            "Number.isSafeInteger",
            "isFinite",
            "isNaN",
        ];
        let f64_paths = [
            "Date.prototype.getTime",
            "Date.prototype.valueOf",
            "Date.prototype.getFullYear",
            "Date.prototype.getUTCFullYear",
            "Date.prototype.getMonth",
            "Date.prototype.getUTCMonth",
            "Date.prototype.getDate",
            "Date.prototype.getUTCDate",
            "Date.prototype.getDay",
            "Date.prototype.getUTCDay",
            "Date.prototype.getHours",
            "Date.prototype.getUTCHours",
            "Date.prototype.getMinutes",
            "Date.prototype.getUTCMinutes",
            "Date.prototype.getSeconds",
            "Date.prototype.getUTCSeconds",
            "Date.prototype.getMilliseconds",
            "Date.prototype.getUTCMilliseconds",
            "Date.prototype.getTimezoneOffset",
            "Date.prototype.setTime",
            "Number.parseInt",
            "Number.parseFloat",
            "parseInt",
            "parseFloat",
            "Number.prototype.valueOf",
        ];
        let str_paths = [
            "String.fromCharCode",
            "String.fromCodePoint",
            "String.prototype.padStart",
            "String.prototype.padEnd",
            "String.prototype.repeat",
            "String.prototype.trimStart",
            "String.prototype.trimEnd",
            "String.prototype.replaceAll",
            "String.prototype.concat",
            "Date.prototype.toISOString",
            "Boolean.prototype.toString",
            "Number.prototype.toString",
            "Object.prototype.toString",
            "Array.prototype.toString",
            "encodeURI",
            "encodeURIComponent",
            "decodeURI",
            "decodeURIComponent",
        ];
        let mut realm = wind::realm::Realm::new_unshared().expect("realm");
        let natives = resolve_natives(&mut realm.vm);
        for (paths, expected) in [
            (&any_paths[..], (IrType::Any, Tier::Tier2Guarded)),
            (&bool_paths[..], (IrType::Bool, Tier::Tier2Guarded)),
            (&f64_paths[..], (IrType::F64, Tier::Tier2Guarded)),
            (&str_paths[..], (IrType::Str, Tier::Tier2Guarded)),
        ] {
            for &path in paths {
                assert_eq!(
                    builtin_return(path),
                    expected,
                    "unexpected return for {path}"
                );
                assert!(
                    natives.contains_key(path),
                    "native path did not resolve: {path}"
                );
            }
        }
        assert_eq!(
            builtin_return("Array.prototype.unshift"),
            (IrType::I32, Tier::Tier2Guarded),
            "unexpected return for Array.prototype.unshift"
        );
        assert_eq!(
            builtin_return("Object.defineProperty"),
            (IrType::Any, Tier::Tier2Guarded),
            "unexpected return for Object.defineProperty"
        );
        for path in ["Array.prototype.unshift", "Object.defineProperty"] {
            assert!(
                natives.contains_key(path),
                "native path did not resolve: {path}"
            );
        }
        for path in ["Object.keys", "Object.values", "Object.entries"] {
            assert_eq!(
                builtin_return(path),
                (IrType::Array(Box::new(IrType::Any)), Tier::Tier2Guarded),
                "unexpected return for {path}"
            );
            assert!(
                natives.contains_key(path),
                "native path did not resolve: {path}"
            );
        }
        for (path, expected) in [
            ("Math.clz32", (IrType::I32, Tier::Tier1Proven)),
            ("Math.imul", (IrType::I32, Tier::Tier1Proven)),
            ("Math.fround", (IrType::F64, Tier::Tier1Proven)),
            ("Math.cbrt", (IrType::F64, Tier::Tier1Proven)),
            ("Math.hypot", (IrType::F64, Tier::Tier1Proven)),
            ("Math.log2", (IrType::F64, Tier::Tier1Proven)),
            ("Math.log10", (IrType::F64, Tier::Tier1Proven)),
            ("Math.expm1", (IrType::F64, Tier::Tier1Proven)),
            ("Math.log1p", (IrType::F64, Tier::Tier1Proven)),
        ] {
            assert_eq!(
                builtin_return(path),
                expected,
                "unexpected return for {path}"
            );
            assert!(
                natives.contains_key(path),
                "native path did not resolve: {path}"
            );
        }
    }
}
