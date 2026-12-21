// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval runtime execution and arguments object construction.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ClosureData, ElementsKind, FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ChunkId, ShapeId, SymbolId, Value};

use crate::vm::frame::{CallFrame, FRAME_IS_INVOKE, FRAME_IS_STRICT};
use crate::vm::{call, iter, property, property_cold, upvalue, CallOutcome, ExtOutcome, Vm};

use super::{error_outcome, read_reg, set_dest, ExtArgs};

const EVAL_SCOPE_MARKER: &str = "\u{1}ks-eval-scope|";
const EVAL_LEX_SCOPE_PREFIX: &str = "\u{1}ks-eval-lex-scope|";
const EVAL_STATE_PREFIX: &str = "\u{1}ks-eval-state|";
const DYNAMIC_SCOPE_MARKER: &str = "\u{1}ks-dynamic-scope";

/// Global writes from scripts and direct eval must mirror the global object.
#[rustfmt::skip]
pub(super) fn is_direct_eval_chunk(_vm: &mut Vm) -> bool { true }

#[rustfmt::skip]
fn last_chunk(vm: &Vm) -> Option<ChunkId> { vm.frames.last().map(|f| f.chunk) }
#[rustfmt::skip]
fn chunk_named(vm: &Vm, chunk: ChunkId, name: &str) -> bool {
    vm.chunks.get(chunk).and_then(|e| e.as_resident()).is_some_and(|b| vm.atoms.resolve(b.name) == Some(name))
}
#[rustfmt::skip]
fn is_eval_chunk(vm: &mut Vm) -> bool {
    vm.frames.last().copied().is_some_and(|f| chunk_named(vm, f.chunk, "eval"))
}
#[rustfmt::skip]
fn is_indirect_eval_frame(vm: &Vm, frame: CallFrame) -> bool {
    if !frame.has_flag(FRAME_IS_INVOKE) || !chunk_named(vm, frame.chunk, "script") { return false; }
    vm.global_object.is_none_or(|g| vm.regs.get(frame.reg_base as usize).copied().and_then(Value::as_object) == Some(g))
}
#[rustfmt::skip]
fn is_indirect_eval_script(vm: &Vm) -> bool {
    vm.frames.len() > 1 && vm.frames.last().copied().is_some_and(|f| is_indirect_eval_frame(vm, f))
}
#[rustfmt::skip]
fn scope_object_id(vm: &mut Vm, key: Atom) -> Option<crate::value::ObjectId> {
    vm.global_binding(key).and_then(|b| b.value.as_object())
}
#[rustfmt::skip]
fn alloc_scope_object(vm: &mut Vm) -> Option<crate::value::ObjectId> {
    let raw = vm.heap.alloc_dict(DictObject::new());
    let mut h = ObjHeader::new(ObjectKind::Ordinary);
    h.shape = ShapeId::DICT; h.aux = raw.raw(); h.proto = None;
    Some(vm.rooted_alloc_object(SlabClass::Class3, h))
}
#[rustfmt::skip]
fn eval_key(vm: &mut Vm, prefix: &str, chunk: ChunkId) -> Atom {
    vm.atoms.intern(&format!("{prefix}{}", chunk.0.get()))
}
#[rustfmt::skip]
fn eval_lex_scope(vm: &mut Vm, chunk: ChunkId) -> Option<crate::value::ObjectId> {
    let key = eval_key(vm, EVAL_LEX_SCOPE_PREFIX, chunk);
    scope_object_id(vm, key)
}
#[rustfmt::skip]
fn ensure_eval_lex_scope(vm: &mut Vm, chunk: ChunkId) -> Option<crate::value::ObjectId> {
    if let Some(id) = eval_lex_scope(vm, chunk) { return Some(id); }
    let value = Value::from_object(alloc_scope_object(vm)?);
    let key = eval_key(vm, EVAL_LEX_SCOPE_PREFIX, chunk);
    vm.declare_global(key, value, true);
    value.as_object()
}
#[rustfmt::skip]
fn scope_get(vm: &Vm, id: crate::value::ObjectId, atom: Atom) -> Option<Value> {
    let h = vm.heap.header(id);
    if h.kind != ObjectKind::Ordinary || h.shape != ShapeId::DICT { return None; }
    vm.heap.dicts.get_raw(h.aux)?.get(atom).map(|e| e.value)
}
#[rustfmt::skip]
fn scope_set(vm: &mut Vm, id: crate::value::ObjectId, atom: Atom, value: Value) -> bool {
    let h = vm.heap.header(id);
    if h.kind != ObjectKind::Ordinary || h.shape != ShapeId::DICT { return false; }
    let Some(dict) = vm.heap.dicts.get_raw_mut(h.aux) else { return false; };
    dict.insert(atom, PropertyFlags::DEFAULT, value, Value::UNDEFINED);
    true
}
#[rustfmt::skip]
fn dynamic_scope_of(vm: &Vm, frame: CallFrame) -> Option<crate::value::ObjectId> {
    if !frame.has_cold() { return None; }
    let id = vm.cold_frames.get(frame.cold_idx as usize)?.dynamic_env?;
    let h = vm.heap.header(id);
    if h.kind == ObjectKind::Generator { return vm.heap.generators.get_raw(h.payload as u32)?.eval_scope; }
    if h.kind != ObjectKind::Ordinary || h.shape != ShapeId::DICT { return None; }
    let marked = vm.heap.dicts.get_raw(h.aux)?.iter()
        .any(|e| vm.atoms.resolve(e.atom) == Some(DYNAMIC_SCOPE_MARKER) && e.value == Value::TRUE);
    marked.then_some(id)
}
#[rustfmt::skip]
fn ensure_dynamic_scope(vm: &mut Vm, frame_index: usize) -> Option<crate::value::ObjectId> {
    let frame = *vm.frames.get(frame_index)?;
    if let Some(id) = dynamic_scope_of(vm, frame) { return Some(id); }
    let env = if frame.has_cold() { vm.cold_frames.get(frame.cold_idx as usize)?.dynamic_env } else { None };
    let holder = env.map(|id| vm.heap.header(id)).filter(|h| h.kind != ObjectKind::Ordinary);
    if holder.is_some_and(|h| h.kind != ObjectKind::Generator) || frame_index + 1 != vm.frames.len() { return None; }
    let object = alloc_scope_object(vm)?;
    let marker = vm.atoms.intern(DYNAMIC_SCOPE_MARKER);
    scope_set(vm, object, marker, Value::TRUE);
    if let Some(h) = holder { vm.heap.generators.get_raw_mut(h.payload as u32)?.eval_scope = Some(object); return Some(object); }
    let cold_idx = call::ensure_cold_frame_for_init(vm) as usize;
    vm.cold_frames.get_mut(cold_idx)?.dynamic_env = Some(object);
    Some(object)
}
/// Allocates a caller register slot for a new sloppy direct-eval binding. Only names this
/// frame already holds decide the slot, so earlier calls never use up the range.
#[rustfmt::skip]
fn add_dynamic_binding(vm: &mut Vm, frame_index: usize, atom: Atom) -> Option<u8> {
    let frame = *vm.frames.get(frame_index)?;
    let held = dynamic_scope_of(vm, frame).and_then(|scope| scope_get(vm, scope, atom)).and_then(Value::as_i32);
    if let Some(slot) = held { return u8::try_from(slot).ok(); }
    if frame_index + 1 != vm.frames.len() { return None; }
    let fixed = iter::reserve_eval_slots(vm, frame)?;
    let scope = ensure_dynamic_scope(vm, frame_index)?;
    let names = vm.heap.dicts.get_raw(vm.heap.header(scope).aux)?;
    let slot = (fixed.max(240)..255).find(|&slot| names.iter().all(|e| e.value.as_i32() != Some(i32::from(slot))))?;
    let top = call::caller_top(vm, frame);
    if vm.regs.len() < top { vm.regs.resize(top, Value::UNDEFINED); }
    vm.regs[frame.reg_base as usize + usize::from(slot)] = Value::UNDEFINED;
    scope_set(vm, scope, atom, Value::from_i32(i32::from(slot)));
    Some(slot as u8)
}
#[rustfmt::skip]
fn dynamic_lookup(vm: &Vm, atom: Atom) -> Option<Value> {
    for &frame in vm.frames.iter().rev() {
        let Some(scope) = dynamic_scope_of(vm, frame) else { continue; };
        let Some(slot) = scope_get(vm, scope, atom).and_then(Value::as_i32) else { continue; };
        return Some(vm.regs.get(frame.reg_base as usize + slot as usize).copied().unwrap_or(Value::UNDEFINED));
    }
    None
}
#[rustfmt::skip]
fn dynamic_store(vm: &mut Vm, atom: Atom, value: Value) -> bool {
    for index in (0..vm.frames.len()).rev() {
        let frame = vm.frames[index];
        let Some(scope) = dynamic_scope_of(vm, frame) else { continue; };
        let Some(slot) = scope_get(vm, scope, atom).and_then(Value::as_i32) else { continue; };
        if let Some(reg) = vm.regs.get_mut(frame.reg_base as usize + slot as usize) { *reg = value; return true; }
    }
    false
}
#[rustfmt::skip]
fn eval_chunks(vm: &Vm) -> Vec<ChunkId> {
    let frames: Vec<CallFrame> = vm.frames.iter().copied().rev().collect();
    frames.into_iter().filter(|f| is_indirect_eval_frame(vm, *f)).map(|f| f.chunk).collect()
}
#[rustfmt::skip]
fn ephemeral_scope_lookup(vm: &mut Vm, atom: Atom) -> Option<Value> {
    for chunk in eval_chunks(vm) {
        let Some(scope) = eval_lex_scope(vm, chunk) else { continue; };
        if let Some(value) = scope_get(vm, scope, atom) { return Some(value); }
    }
    None
}
#[rustfmt::skip]
fn ephemeral_scope_store(vm: &mut Vm, atom: Atom, value: Value) -> bool {
    for chunk in eval_chunks(vm) {
        let Some(scope) = eval_lex_scope(vm, chunk) else { continue; };
        if scope_get(vm, scope, atom).is_some() { scope_set(vm, scope, atom, value); return true; }
    }
    false
}

const LEXICAL_MARKER_BIT: u32 = 0x4000_0000;
const GLOBAL_VAR_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::ENUMERABLE);

fn lexical_marker(atom: Atom) -> Atom {
    Atom::from_symbol(SymbolId(atom.0 | LEXICAL_MARKER_BIT))
}

pub(super) fn is_lexical_global(vm: &Vm, atom: Atom) -> bool {
    vm.global_index.contains_key(&lexical_marker(atom))
}

fn global_name(vm: &Vm, atom: Atom) -> String {
    vm.atoms.resolve(atom).unwrap_or("<global>").to_owned()
}

pub(crate) fn tdz_error(vm: &Vm, atom: Atom) -> JsError {
    let name = global_name(vm, atom);
    JsError::new(
        ErrorKind::ReferenceError,
        format!("Cannot access '{name}' before initialization"),
    )
}

fn not_defined_error(vm: &Vm, atom: Atom) -> JsError {
    let name = global_name(vm, atom);
    JsError::new(ErrorKind::ReferenceError, format!("{name} is not defined"))
}

pub(crate) enum GlobalLookup {
    Value(Value),
    Tdz,
    Missing,
}

pub(crate) fn lookup_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
) -> Result<GlobalLookup, JsError> {
    if let Some(&(ns_atom, prop_atom)) = vm.live_globals.get(&atom) {
        let Some(namespace) = vm.global_binding(ns_atom).map(|binding| binding.value) else {
            return Ok(GlobalLookup::Missing);
        };
        let value = property::get_property(vm, host, namespace, prop_atom)?;
        return Ok(GlobalLookup::Value(value));
    }
    if let Some(value) = dynamic_lookup(vm, atom) {
        return Ok(GlobalLookup::Value(value));
    }
    if let Some(value) = ephemeral_scope_lookup(vm, atom) {
        return Ok(if value.is_empty() {
            GlobalLookup::Tdz
        } else {
            GlobalLookup::Value(value)
        });
    }
    if let Some(binding) = vm.global_binding(atom) {
        return Ok(if binding.defined {
            GlobalLookup::Value(binding.value)
        } else {
            GlobalLookup::Tdz
        });
    }
    if let Some(global) = vm.global_object {
        let target = Value::from_object(global);
        if property_cold::has_property_full(vm, host, target, atom)? {
            let value = property::get_property(vm, host, target, atom)?;
            return Ok(GlobalLookup::Value(value));
        }
    }
    Ok(GlobalLookup::Missing)
}

pub(crate) fn is_global_object(vm: &Vm, value: Value) -> bool {
    matches!((value.as_object(), vm.global_object), (Some(id), Some(global)) if id == global)
}

#[rustfmt::skip]
fn eval_state_scope(vm: &mut Vm, chunk: ChunkId) -> Option<crate::value::ObjectId> {
    let key = eval_key(vm, EVAL_STATE_PREFIX, chunk);
    scope_object_id(vm, key)
}
#[rustfmt::skip]
fn eval_state_scope_init(vm: &mut Vm, chunk: ChunkId) -> Option<crate::value::ObjectId> {
    if let Some(id) = eval_state_scope(vm, chunk) { return Some(id); }
    let value = Value::from_object(alloc_scope_object(vm)?);
    let key = eval_key(vm, EVAL_STATE_PREFIX, chunk);
    vm.declare_global(key, value, true);
    value.as_object()
}
#[rustfmt::skip]
fn record_eval_created(vm: &mut Vm, atom: Atom) {
    let Some(frame) = vm.frames.last().copied() else { return; };
    let Some(state) = eval_state_scope_init(vm, frame.chunk) else { return; };
    scope_set(vm, state, atom, Value::TRUE);
}
#[rustfmt::skip]
fn rollback_eval_created(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(frame) = vm.frames.last().copied() else { return; };
    let Some(state) = eval_state_scope(vm, frame.chunk) else { return; };
    let Some(global) = vm.global_object else { return; };
    let aux = vm.heap.header(state).aux;
    let atoms: Vec<Atom> = vm.heap.dicts.get_raw(aux).map(|d| d.iter().map(|e| e.atom).collect()).unwrap_or_default();
    for atom in atoms {
        let _ = property::delete_property(vm, host, Value::from_object(global), atom);
        clear_global_identifier(vm, atom);
    }
}
#[rustfmt::skip]
pub(crate) fn declare_global_lexical(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, atom: Atom) -> Result<(), JsError> {
    if is_indirect_eval_script(vm) {
        let Some(chunk) = last_chunk(vm) else { return Ok(()); };
        let Some(scope) = ensure_eval_lex_scope(vm, chunk) else { return Ok(()); };
        if scope_get(vm, scope, atom).is_none() { scope_set(vm, scope, atom, Value::EMPTY); }
        return Ok(());
    }
    if let Some(global) = vm.global_object {
        let key = property::atom_key_value(vm, atom);
        if let Some(desc) = property::get_own_property_desc(vm, host, Value::from_object(global), key)?
            && desc.configurable == Some(false) {
            let name = global_name(vm, atom);
            return Err(JsError::new(ErrorKind::SyntaxError, format!("Identifier '{name}' has already been declared")));
        }
    }
    let marker = lexical_marker(atom);
    if vm.global_binding(marker).is_none() { vm.declare_global(marker, Value::UNDEFINED, true); }
    if !vm.global_binding(atom).is_some_and(|b| b.defined) { vm.declare_global(atom, Value::EMPTY, false); }
    Ok(())
}
#[rustfmt::skip]
pub(crate) fn declare_global_var(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, atom: Atom) -> Result<(), JsError> {
    let indirect = is_indirect_eval_script(vm);
    let eval_ctx = indirect || is_eval_chunk(vm);
    if indirect && vm.frames.last().is_some_and(|f| f.has_flag(FRAME_IS_STRICT)) {
        let Some(chunk) = last_chunk(vm) else { return Ok(()); };
        let Some(scope) = ensure_eval_lex_scope(vm, chunk) else { return Ok(()); };
        if scope_get(vm, scope, atom).is_none() { scope_set(vm, scope, atom, Value::UNDEFINED); }
        return Ok(());
    }
    if eval_ctx && is_lexical_global(vm, atom) {
        let name = global_name(vm, atom);
        rollback_eval_created(vm, host);
        return Err(JsError::new(ErrorKind::SyntaxError, format!("Identifier '{name}' has already been declared")));
    }
    if eval_ctx && let Some(global) = vm.global_object {
        let key = property::atom_key_value(vm, atom);
        if let Some(desc) = property::get_own_property_desc(vm, host, Value::from_object(global), key)?
            && desc.configurable == Some(false) && desc.writable != Some(true) {
            rollback_eval_created(vm, host);
            return Err(JsError::new(ErrorKind::TypeError, "cannot declare restricted global property"));
        }
    }
    if vm.global_binding(atom).is_some_and(|b| b.defined) { return Ok(()); }
    let mut value = Value::UNDEFINED;
    if let Some(global) = vm.global_object {
        let key = property::atom_key_value(vm, atom);
        if let Some(desc) = property::get_own_property_desc(vm, host, Value::from_object(global), key)? {
            value = desc.value.unwrap_or(Value::UNDEFINED);
            if eval_ctx && desc.configurable == Some(true) && desc.writable != Some(true) {
                let _ = property_cold::define_data_property(vm, host, global, atom, Value::UNDEFINED, PropertyFlags::DEFAULT)?;
            }
        } else {
            if !vm.heap.header(global).is_extensible() {
                rollback_eval_created(vm, host);
                return Err(JsError::new(ErrorKind::TypeError, "cannot define global property"));
            }
            let flags = if eval_ctx { PropertyFlags::DEFAULT } else { GLOBAL_VAR_FLAGS };
            if !property_cold::define_data_property(vm, host, global, atom, Value::UNDEFINED, flags)? {
                rollback_eval_created(vm, host);
                return Err(JsError::new(ErrorKind::TypeError, "cannot define global property"));
            }
            if eval_ctx { record_eval_created(vm, atom); }
        }
    } else if eval_ctx {
        record_eval_created(vm, atom);
    }
    vm.declare_global(atom, value, true);
    Ok(())
}
#[rustfmt::skip]
pub(crate) fn assign_global_identifier(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, atom: Atom, value: Value, strict: bool) -> Result<bool, JsError> {
    if dynamic_store(vm, atom, value) || ephemeral_scope_store(vm, atom, value) { return Ok(true); }
    if is_lexical_global(vm, atom) { vm.declare_global(atom, value, true); return Ok(true); }
    let has_binding = vm.global_binding(atom).is_some();
    let Some(global) = vm.global_object else {
        if strict && !has_binding { return Err(not_defined_error(vm, atom)); }
        vm.declare_global(atom, value, true);
        return Ok(true);
    };
    let target = Value::from_object(global);
    let has_property = property_cold::has_property_full(vm, host, target, atom)?;
    if strict && !has_binding && !has_property { return Err(not_defined_error(vm, atom)); }
    let written = property::set_property(vm, host, target, atom, value, strict)?;
    if written { vm.declare_global(atom, value, true); }
    Ok(written)
}
#[rustfmt::skip]
pub(crate) fn sync_global_write(vm: &mut Vm, atom: Atom, value: Value) {
    if !is_lexical_global(vm, atom) { vm.declare_global(atom, value, true); }
}
#[rustfmt::skip]
pub(crate) fn clear_global_identifier(vm: &mut Vm, atom: Atom) {
    if is_lexical_global(vm, atom) { return; }
    let Some(slot) = vm.global_index.remove(&atom) else { return; };
    let index = slot as usize;
    if index >= vm.globals.len() { return; }
    vm.globals.swap_remove(index);
    if index < vm.globals.len() {
        let moved = vm.globals[index].atom;
        vm.global_index.insert(moved, slot);
    }
}
#[rustfmt::skip]
pub(super) fn write_global_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, atom: Atom, value: Value) -> bool {
    assign_global_identifier(vm, host, atom, value, false).unwrap_or(false)
}

fn is_intrinsic_eval(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| vm.atoms.resolve(native.name) == Some("eval"))
}

fn eval_scope_bindings(vm: &mut Vm, chunk: ChunkId) -> (bool, bool, u32, Vec<(Atom, u16, u8)>) {
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return (false, false, 0, Vec::new());
    };
    let text = body.consts.iter().find_map(|value| {
        let id = value.as_string()?;
        let text = vm.heap.strings.to_rust_string_lossy(id);
        text.starts_with(EVAL_SCOPE_MARKER).then_some(text)
    });
    let Some(text) = text else {
        return (false, false, 0, Vec::new());
    };
    let mut parts = text[EVAL_SCOPE_MARKER.len()..].split('|');
    let kind = parts.next().unwrap_or("");
    let arrow = kind == "arrow";
    let script = kind == "script";
    let param_end = parts.next().and_then(|text| text.parse().ok()).unwrap_or(0);
    let mut bindings = Vec::new();
    let (regs, upvalues) = (usize::from(body.max_regs), body.upvalues.len());
    for entry in parts
        .next()
        .unwrap_or("")
        .split(';')
        .filter(|entry| !entry.is_empty())
    {
        let mut fields = entry.split('=');
        let (Some(name), Some(slot), Some(tag)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Ok(slot) = slot.parse::<u16>() else {
            continue;
        };
        let limit = if tag == "u" { upvalues } else { regs };
        if usize::from(slot) >= limit {
            continue;
        }
        let kind = match tag {
            "v" => 0,
            "f" => 2,
            "p" => 3,
            "a" => 4,
            "c" => 5,
            "u" => 6,
            _ => 1,
        };
        bindings.push((vm.atoms.intern(name), slot, kind));
    }
    (arrow, script, param_end, bindings)
}

#[rustfmt::skip]
fn pat_names(arena: &crate::parser::ast::AstArena, pat: crate::parser::ast::PatId, out: &mut Vec<Atom>) {
    use crate::parser::ast::{PatKind, PatProp};
    if pat.is_none() { return; }
    match &arena.pat(pat).kind {
        PatKind::Ident(a) => out.push(*a),
        PatKind::Array { elems } => for &item in arena.pat_items(*elems) { pat_names(arena, item, out); },
        PatKind::Object { props } => for prop in arena.pat_props(*props) { match prop {
            PatProp::KeyValue { value, .. } => pat_names(arena, *value, out),
            PatProp::Shorthand { name, .. } => out.push(*name),
            PatProp::Rest(inner) => pat_names(arena, *inner, out),
        }},
        PatKind::Default { pat, .. } | PatKind::Rest(pat) => pat_names(arena, *pat, out),
    }
}
#[rustfmt::skip]
fn decl_pats(arena: &crate::parser::ast::AstArena, range: crate::parser::ast::Range, out: &mut Vec<Atom>) {
    for decl in arena.declarators(range) { pat_names(arena, decl.pat, out); }
}
#[rustfmt::skip]
fn dynamic_declared_names(program: &crate::parser::ast::Program) -> Vec<Atom> {
    use crate::parser::ast::{ForHead, ForInit, StmtId, StmtKind, VarKind};
    fn walk(arena: &crate::parser::ast::AstArena, stmts: &[StmtId], top: bool, out: &mut Vec<Atom>) {
        for &stmt in stmts {
            if stmt.is_none() { continue; }
            match &arena.stmt(stmt).kind {
                StmtKind::VarDecl { kind: VarKind::Var, decls } => decl_pats(arena, *decls, out),
                StmtKind::FunctionDecl { func } if top =>
                    if let Some(atom) = arena.functions[func.0 as usize].name { out.push(atom); },
                StmtKind::Block { body } => walk(arena, arena.stmt_items(*body), false, out),
                StmtKind::If { consequent, alternate, .. } => walk(arena, &[*consequent, *alternate], false, out),
                StmtKind::For { init, body, .. } => {
                    if let ForInit::Var(VarKind::Var, decls) = init { decl_pats(arena, *decls, out); }
                    walk(arena, &[*body], false, out);
                }
                StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                    if let ForHead::Var(VarKind::Var, decls) = left { decl_pats(arena, *decls, out); }
                    walk(arena, &[*body], false, out);
                }
                StmtKind::While { body, .. } | StmtKind::DoWhile { body, .. }
                | StmtKind::With { body, .. } | StmtKind::Labeled { body, .. } => walk(arena, &[*body], false, out),
                StmtKind::Switch { cases, .. } => for case in arena.cases(*cases) { walk(arena, arena.stmt_items(case.consequent), false, out); },
                StmtKind::Try { block, handler, finalizer } => {
                    walk(arena, &[*block, *finalizer], false, out);
                    if let Some(c) = handler { walk(arena, &[c.body], false, out); }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&program.arena, program.statements(), true, &mut out);
    out
}
const PARAM_OLD: &str = "\u{1}ks-param-old";
const PARAM_NEW: &str = "\u{1}ks-param-new";
const PARAM_END: &str = "\u{1}ks-param-end";
#[rustfmt::skip]
fn record_param_remap(vm: &mut Vm, frame_index: usize, old_slot: u16, new_slot: u8, end: u32) {
    let Some(scope) = ensure_dynamic_scope(vm, frame_index) else { return; };
    for (name, value) in [(PARAM_OLD, old_slot as i32), (PARAM_NEW, new_slot as i32), (PARAM_END, end as i32)] {
        let atom = vm.atoms.intern(name);
        scope_set(vm, scope, atom, Value::from_i32(value));
    }
}
#[rustfmt::skip]
pub(super) fn remap_param_upvalue(vm: &mut Vm, object: crate::value::ObjectId, instr_pc: u32, child_index: usize) {
    let Some(frame) = vm.frames.last().copied() else { return; };
    let Some(scope) = dynamic_scope_of(vm, frame) else { return; };
    let old_atom = vm.atoms.intern(PARAM_OLD);
    let new_atom = vm.atoms.intern(PARAM_NEW);
    let end_atom = vm.atoms.intern(PARAM_END);
    let Some(old) = scope_get(vm, scope, old_atom).and_then(Value::as_i32) else { return; };
    let Some(new) = scope_get(vm, scope, new_atom).and_then(Value::as_i32) else { return; };
    let Some(end) = scope_get(vm, scope, end_atom).and_then(Value::as_i32) else { return; };
    if instr_pc >= end as u32 { return; }
    let Some(child_chunk) = vm.chunks.get(frame.chunk).and_then(|e| e.as_resident())
        .and_then(|b| b.child_chunks.get(child_index).copied()) else { return; };
    let descriptors = vm.chunks.get(child_chunk).and_then(|e| e.as_resident()).map(|b| b.upvalues.clone()).unwrap_or_default();
    let new_up = upvalue::capture_upvalue(vm, frame.reg_base + new as u32);
    let header = vm.heap.header(object);
    if let Some(data) = vm.heap.closures.get_raw_mut(header.payload as u32) {
        for (i, d) in descriptors.iter().enumerate() {
            if d.is_local && d.index == old as u16 && let Some(slot) = data.upvalues.get_mut(i) { *slot = new_up; }
        }
    }
}
#[rustfmt::skip]
fn top_function_names(program: &crate::parser::ast::Program) -> Vec<Atom> {
    use crate::parser::ast::StmtKind;
    let arena = &program.arena;
    let mut out = Vec::new();
    for &stmt in program.statements() {
        if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
            && let Some(atom) = arena.functions[func.0 as usize].name { out.push(atom); }
    }
    out
}
#[rustfmt::skip]
fn strip_conflicting_annex_b(program: &mut crate::parser::ast::Program) {
    use crate::parser::ast::{StmtId, StmtKind, VarKind};
    fn walk(arena: &crate::parser::ast::AstArena, stmts: &[StmtId], top: bool, lex: &[Atom], out: &mut Vec<StmtId>) {
        for &stmt in stmts {
            if stmt.is_none() { continue; }
            match &arena.stmt(stmt).kind {
                StmtKind::FunctionDecl { func } if !top =>
                    if let Some(atom) = arena.functions[func.0 as usize].name
                        && lex.contains(&atom) { out.push(stmt); },
                StmtKind::Block { body } => walk(arena, arena.stmt_items(*body), false, lex, out),
                StmtKind::If { consequent, alternate, .. } => walk(arena, &[*consequent, *alternate], false, lex, out),
                StmtKind::For { body, .. } | StmtKind::ForIn { body, .. } | StmtKind::ForOf { body, .. }
                | StmtKind::While { body, .. } | StmtKind::DoWhile { body, .. }
                | StmtKind::With { body, .. } | StmtKind::Labeled { body, .. } => walk(arena, &[*body], false, lex, out),
                StmtKind::Switch { cases, .. } => for case in arena.cases(*cases) { walk(arena, arena.stmt_items(case.consequent), false, lex, out); },
                StmtKind::Try { block, handler, finalizer } => {
                    walk(arena, &[*block, *finalizer], false, lex, out);
                    if let Some(c) = handler { walk(arena, &[c.body], false, lex, out); }
                }
                _ => {}
            }
        }
    }
    let mut lex = Vec::new();
    for &stmt in program.statements() {
        if stmt.is_none() { continue; }
        match &program.arena.stmt(stmt).kind {
            StmtKind::VarDecl { kind: VarKind::Let | VarKind::Const, decls } => decl_pats(&program.arena, *decls, &mut lex),
            StmtKind::ClassDecl { class } =>
                if let Some(atom) = program.arena.classes[class.0 as usize].name { lex.push(atom); },
            _ => {}
        }
    }
    if lex.is_empty() { return; }
    let mut hits = Vec::new();
    walk(&program.arena, program.statements(), true, &lex, &mut hits);
    for id in hits { program.arena.stmts[id.0 as usize].kind = StmtKind::Empty; }
}

fn make_eval_closure(vm: &mut Vm, chunk: ChunkId, frame_index: usize) -> Result<Value, JsError> {
    let frame = vm.frames[frame_index];
    let descriptors = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .map(|body| body.upvalues.clone())
        .unwrap_or_default();
    let base = vm.enter_roots();
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let object = vm.heap.alloc_object(SlabClass::Class2, header);
    let value = Value::from_object(object);
    vm.heap.roots.push(value);
    let upvalues = upvalue::resolve_upvalues(vm, frame_index, frame.reg_base, &descriptors);
    let home = upvalue::closure_home(vm, frame.closure);
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env: None,
        upvalues,
        home,
    });
    let mut patched = vm.heap.header(object);
    patched.payload = u64::from(index);
    vm.heap.set_header(object, &patched);
    vm.exit_roots(base);
    Ok(value)
}

pub(super) fn direct_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> ExtOutcome {
    let callee = read_reg(vm, base, args.reg0());
    if !is_intrinsic_eval(vm, callee) {
        let outcome = call::call_ic(vm, host, args.reg0(), args.b1(), instr_pc, instr_pc + 2);
        return match outcome {
            CallOutcome::Pushed => ExtOutcome::Pushed,
            CallOutcome::Value(_) => ExtOutcome::Continue,
            CallOutcome::Caught => ExtOutcome::Caught,
            CallOutcome::Unhandled => ExtOutcome::Unhandled,
        };
    }
    let window = usize::from(args.reg0());
    let arg = if args.b1() == 0 {
        Value::UNDEFINED
    } else {
        vm.regs
            .get(base + window + 2)
            .copied()
            .unwrap_or(Value::UNDEFINED)
    };
    let Some(source_id) = arg.as_string() else {
        set_dest(vm, base + window, arg);
        return ExtOutcome::Continue;
    };
    let source = vm.heap.strings.to_rust_string_lossy(source_id);
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    let strict = frame.has_flag(FRAME_IS_STRICT);
    if !strict {
        let slot = frame.reg_base as usize;
        if vm
            .regs
            .get(slot)
            .is_some_and(|value| value.is_undefined() || value.is_null())
            && let Some(global) = vm.global_object
            && let Some(entry) = vm.regs.get_mut(slot)
        {
            *entry = Value::from_object(global);
        }
    }
    let result = (|| -> Result<Value, JsError> {
        let in_method = upvalue::closure_home(vm, frame.closure).is_some();
        let mut program =
            crate::parser::parse_direct_eval(&source, &mut vm.atoms, strict, in_method)?;
        let current_index = vm.frames.len() - 1;
        let mut env_index = current_index;
        while env_index > 0 && chunk_named(vm, vm.frames[env_index].chunk, "eval") {
            env_index -= 1;
        }
        let env_frame = vm.frames[env_index];
        let (arrow, script, param_end, mut bindings) = eval_scope_bindings(vm, env_frame.chunk);
        let in_params = env_index == current_index && instr_pc < param_end;
        let mut param_old = None;
        if in_params && arrow {
            if let Some(entry) = bindings
                .iter()
                .find(|entry| entry.0 == vm.atoms.intern("arguments") && matches!(entry.2, 0..=2))
            {
                param_old = Some(entry.1);
            }
            bindings.retain(|entry| matches!(entry.2, 3 | 4 | 6));
        }
        let declared = if program.strict {
            Vec::new()
        } else {
            program
                .eval_declared_names()
                .into_iter()
                .collect::<Vec<_>>()
        };
        let dynamic = if program.strict || script {
            Vec::new()
        } else {
            dynamic_declared_names(&program)
        };
        if !program.strict && script {
            for &atom in &declared {
                if is_lexical_global(vm, atom) {
                    let name = global_name(vm, atom);
                    return Err(JsError::new(
                        ErrorKind::SyntaxError,
                        format!("Identifier '{name}' has already been declared"),
                    ));
                }
                let Some(global) = vm.global_object else {
                    break;
                };
                let key = property::atom_key_value(vm, atom);
                if let Ok(Some(desc)) =
                    property::get_own_property_desc(vm, host, Value::from_object(global), key)
                    && desc.configurable == Some(false)
                    && desc.writable != Some(true)
                {
                    return Err(JsError::new(
                        ErrorKind::TypeError,
                        "cannot declare restricted global property",
                    ));
                }
            }
        }
        let args_atom = vm.atoms.intern("arguments");
        let mut args_new = shadow_captured(vm, env_index, &mut bindings, args_atom, &declared);
        if !program.strict && !script {
            for &atom in &dynamic {
                if bindings.iter().any(|entry| entry.0 == atom) {
                    continue;
                }
                if let Some(slot) = add_dynamic_binding(vm, env_index, atom) {
                    bindings.push((atom, u16::from(slot), 0));
                    if atom == args_atom {
                        args_new = Some(slot);
                    }
                }
            }
        }
        if let Some(old_slot) = param_old
            && let Some(new_slot) = args_new
        {
            record_param_remap(vm, env_index, old_slot, new_slot, param_end);
        }
        if !program.strict {
            strip_conflicting_annex_b(&mut program);
            if script {
                for atom in top_function_names(&program) {
                    let Some(global) = vm.global_object else {
                        break;
                    };
                    let key = property::atom_key_value(vm, atom);
                    if let Ok(Some(desc)) =
                        property::get_own_property_desc(vm, host, Value::from_object(global), key)
                        && desc.configurable == Some(true)
                        && (desc.writable != Some(true) || desc.enumerable != Some(true))
                    {
                        let _ = property_cold::define_data_property(
                            vm,
                            host,
                            global,
                            atom,
                            desc.value.unwrap_or(Value::UNDEFINED),
                            PropertyFlags::DEFAULT,
                        );
                    }
                }
            }
        }
        let chunk = program
            .compile_direct_eval(
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
                &bindings,
                in_params,
                arrow,
                script,
            )
            .map_err(crate::parser::PError::into_inner)?;
        let closure = make_eval_closure(vm, chunk, env_index)?;
        let this = vm
            .regs
            .get(env_frame.reg_base as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        vm.call_value(closure, this, &[], host)
    })();
    match result {
        Ok(value) => {
            set_dest(vm, base + window, value);
            upvalue::resume_rebound(vm, frame.closure, instr_pc + 2)
        }
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

/// A sloppy eval var shadows the binding an arrow captured, so this call's closure gets a
/// frame slot in its place; without a free slot the var stays local to that eval instead.
#[rustfmt::skip]
fn shadow_captured(vm: &mut Vm, env_index: usize, bindings: &mut Vec<(Atom, u16, u8)>, atom: Atom, declared: &[Atom]) -> Option<u8> {
    let index = bindings.iter().position(|entry| entry.0 == atom).filter(|&i| bindings[i].2 == 6)?;
    let frame = *vm.frames.get(env_index)?;
    let shadowed = dynamic_scope_of(vm, frame).and_then(|scope| scope_get(vm, scope, atom)).is_some();
    if !shadowed && !declared.contains(&atom) { return None; }
    let Some(slot) = add_dynamic_binding(vm, env_index, atom) else { bindings.remove(index); return None; };
    if !shadowed && !upvalue::rebind_frame_upvalue(vm, env_index, bindings[index].1, slot) { bindings[index] = (atom, u16::from(slot), 0); }
    Some(slot)
}

fn arguments_thrower(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(JsError::new(
        ErrorKind::TypeError,
        "restricted property access on strict arguments object",
    ))
}

fn strict_thrower(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let key = vm.atoms.intern("__ks_arguments_thrower");
    if let Some(binding) = vm.global_binding(key) {
        return Ok(binding.value);
    }
    let name = vm.atoms.intern("callee");
    let value = vm.register_native(name, arguments_thrower);
    vm.declare_global(key, value, true);
    Ok(value)
}

fn symbol_iterator_atom(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Atom {
    let sym_atom = vm.atoms.intern("Symbol");
    if let Some(binding) = vm.global_binding(sym_atom)
        && binding.value.is_object()
    {
        let key = vm.atoms.intern("iterator");
        if let Ok(value) = property::get_property(vm, host, binding.value, key)
            && let Some(symbol) = value.as_symbol()
        {
            return Atom::from_symbol(symbol);
        }
    }
    Atom::from_symbol(SymbolId(0))
}

pub(super) fn create_arguments_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    frame: CallFrame,
) -> Result<Value, JsError> {
    let argc = usize::from(frame.argc);
    let start = base.saturating_add(1);
    let end = start.saturating_add(argc).min(vm.regs.len());
    let values: Vec<Value> = vm.regs.get(start..end).unwrap_or(&[]).to_vec();
    let root = vm.enter_roots();
    for &value in &values {
        vm.root_temp(value);
    }
    let empty = iter::array_from_values(vm, &[]);
    vm.root_temp(empty);
    let iter_atom = symbol_iterator_atom(vm, host);
    let array_iter = property::get_property(vm, host, empty, iter_atom)?;
    vm.root_temp(array_iter);
    let mut dict = DictObject::new();
    let elements = if values.is_empty() {
        None
    } else {
        Some(
            vm.heap
                .alloc_elements(ElementsKind::PackedValues(values.clone())),
        )
    };
    let hidden = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    dict.insert(
        vm.atoms.intern("length"),
        hidden,
        Value::from_i32(argc as i32),
        Value::UNDEFINED,
    );
    if frame.has_flag(FRAME_IS_STRICT) {
        let thrower = strict_thrower(vm, host)?;
        vm.root_temp(thrower);
        dict.insert(
            vm.atoms.intern("callee"),
            PropertyFlags::ACCESSOR,
            thrower,
            thrower,
        );
    } else {
        dict.insert(
            vm.atoms.intern("callee"),
            hidden,
            Value::from_object(frame.closure),
            Value::UNDEFINED,
        );
    }
    dict.insert(iter_atom, hidden, array_iter, Value::UNDEFINED);
    let raw = vm.heap.alloc_dict(dict);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::DICT;
    header.aux = raw.raw();
    header.elements = elements;
    header.proto = vm.intrinsics.object_proto;
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    vm.exit_roots(root);
    Ok(Value::from_object(id))
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;
    use crate::eval_fresh;

    #[test]
    fn global_object_properties_resolve_as_identifiers() {
        assert_eq!(
            eval_fresh("this.foo = 42; foo").expect("this property"),
            "42"
        );
        assert_eq!(
            eval_fresh("globalThis.bar = 7; bar").expect("globalThis property"),
            "7"
        );
        assert_eq!(
            eval_fresh("this.p = 1; this.p = 2; p").expect("updated property"),
            "2"
        );
        assert_eq!(
            eval_fresh("Object.defineProperty(globalThis, 'g', { get() { return 7; } }); g")
                .expect("global getter"),
            "7"
        );
    }

    #[test]
    fn missing_globals_and_tdz_still_throw() {
        let missing = eval_fresh("bar").expect_err("undeclared global");
        assert_eq!(missing.kind, ErrorKind::ReferenceError);
        assert!(missing.message.contains("bar is not defined"));
        assert_eq!(
            eval_fresh("typeof bar").expect("typeof undeclared"),
            "undefined"
        );
        let tdz = eval_fresh("x; let x = 1;").expect_err("global tdz");
        assert_eq!(tdz.kind, ErrorKind::ReferenceError);
        assert!(tdz.message.contains("before initialization"));
    }

    #[test]
    fn global_declarations_and_deletion_stay_in_sync() {
        assert_eq!(eval_fresh("var v = 3; this.v").expect("var property"), "3");
        assert_eq!(
            eval_fresh("var v = 3; [delete this.v, v].join()").expect("var delete"),
            "false,3"
        );
        assert_eq!(eval_fresh("q = 5; this.q").expect("sloppy property"), "5");
        assert_eq!(
            eval_fresh("this.q = 5; delete globalThis.q; typeof q").expect("delete property"),
            "undefined"
        );
        let deleted = eval_fresh("this.q = 5; delete globalThis.q; q").expect_err("deleted global");
        assert_eq!(deleted.kind, ErrorKind::ReferenceError);
        assert_eq!(
            eval_fresh("let shadow = 4; [shadow, this.hasOwnProperty('shadow')].join()")
                .expect("lexical shadow"),
            "4,false"
        );
        assert_eq!(
            eval_fresh("with ({}) { w = 8; } w").expect("with sloppy global"),
            "8"
        );
    }

    #[test]
    fn global_declaration_restrictions() {
        let restricted = eval_fresh("let undefined;").expect_err("restricted lexical");
        assert_eq!(restricted.kind, ErrorKind::SyntaxError);
        let sealed = eval_fresh("Object.preventExtensions(this); eval('var nope;');")
            .expect_err("non-extensible global var");
        assert_eq!(sealed.kind, ErrorKind::TypeError);
        assert_eq!(
            eval_fresh(
                "eval('var ev = 1;'); \
                 [ev, Object.getOwnPropertyDescriptor(this, 'ev').configurable].join()"
            )
            .expect("eval var configurable"),
            "1,true"
        );
    }
}
