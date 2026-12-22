// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval runtime execution and arguments object construction.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ChunkId, ShapeId, SymbolId, Value};

use crate::vm::eval_scope::parse_eval_scope;
use crate::vm::frame::{CallFrame, FRAME_IS_INVOKE, FRAME_IS_STRICT};
use crate::vm::{call, iter, property, property_cold, upvalue, CallOutcome, ExtOutcome, Vm};

use super::{error_outcome, read_reg, set_dest, with_env, ExtArgs};

const EVAL_LEX_SCOPE_PREFIX: &str = "\u{1}ks-eval-lex-scope|";
const EVAL_STATE_PREFIX: &str = "\u{1}ks-eval-state|";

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
    vm.global_cache.eval_scopes = true;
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
    let Some(mut dict) = vm.heap.dicts.get_raw_mut(h.aux) else { return false; };
    dict.insert(atom, PropertyFlags::DEFAULT, value, Value::UNDEFINED);
    true
}
#[rustfmt::skip]
fn ephemeral_binding(vm: &mut Vm, atom: Atom) -> Option<(crate::value::ObjectId, Value)> {
    if !vm.global_cache.eval_scopes { return None; }
    for index in (0..vm.frames.len()).rev() {
        let frame = vm.frames[index];
        if !is_indirect_eval_frame(vm, frame) { continue; }
        let Some(scope) = eval_lex_scope(vm, frame.chunk) else { continue; };
        if let Some(value) = scope_get(vm, scope, atom) { return Some((scope, value)); }
    }
    None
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
    if let Some((_, value)) = ephemeral_binding(vm, atom) {
        return Ok(if value.is_empty() {
            GlobalLookup::Tdz
        } else {
            GlobalLookup::Value(value)
        });
    }
    if (!vm.is_hidden_global_atom(atom) || vm.hidden_globals_allowed())
        && let Some(binding) = vm.global_binding(atom)
    {
        vm.remember_global(atom);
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
pub(crate) fn declare_global_var(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, atom: Atom, function: bool) -> Result<(), JsError> {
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
    // A function replaces a property it cannot write to. A var leaves every existing one alone.
    if eval_ctx && function && let Some(global) = vm.global_object {
        let key = property::atom_key_value(vm, atom);
        let desc = property::get_own_property_desc(vm, host, Value::from_object(global), key)?;
        if let Some(desc) = desc && desc.writable != Some(true) {
            if desc.configurable == Some(false) {
                rollback_eval_created(vm, host);
                return Err(JsError::new(ErrorKind::TypeError, "cannot declare restricted global property"));
            }
            let _ = property_cold::define_data_property(vm, host, global, atom, Value::UNDEFINED, PropertyFlags::DEFAULT)?;
            clear_global_identifier(vm, atom);
        }
    }
    if vm.is_hidden_global_atom(atom) && vm.hidden_globals_allowed() {
        if vm.global_binding(atom).is_none_or(|b| !b.defined) {
            vm.declare_hidden(atom, Value::UNDEFINED);
        }
        return Ok(());
    }
    if vm.global_binding(atom).is_some_and(|b| b.defined) { return Ok(()); }
    let mut value = Value::UNDEFINED;
    if let Some(global) = vm.global_object {
        let key = property::atom_key_value(vm, atom);
        if let Some(desc) = property::get_own_property_desc(vm, host, Value::from_object(global), key)? {
            // Every read of a getter has to call it, so its value must not be kept.
            if desc.get.is_some() || desc.set.is_some() { return Ok(()); }
            value = desc.value.unwrap_or(Value::UNDEFINED);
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
    if let Some((scope, _)) = ephemeral_binding(vm, atom) { return Ok(scope_set(vm, scope, atom, value)); }
    if is_lexical_global(vm, atom) { vm.declare_global(atom, value, true); return Ok(true); }
    if vm.is_hidden_global_atom(atom) && vm.hidden_globals_allowed() {
        vm.declare_hidden(atom, value);
        return Ok(true);
    }
    if vm.atoms.resolve(atom).is_some_and(crate::module::namespace::is_module_slot) {
        vm.declare_global(atom, value, true);
        return Ok(true);
    }
    let page_hidden = vm.is_hidden_global_atom(atom);
    let has_binding = vm.global_binding(atom).is_some() && !page_hidden;
    let Some(global) = vm.global_object else {
        if strict && !has_binding { return Err(not_defined_error(vm, atom)); }
        if !page_hidden { vm.declare_global(atom, value, true); }
        return Ok(true);
    };
    let target = Value::from_object(global);
    let has_property = property_cold::has_property_full(vm, host, target, atom)?;
    if strict && !has_binding && !has_property { return Err(not_defined_error(vm, atom)); }
    let written = property::set_property(vm, host, target, atom, value, strict)?;
    if written && !page_hidden { cache_global_write(vm, atom, value); }
    Ok(written)
}
#[rustfmt::skip]
pub(crate) fn sync_global_write(vm: &mut Vm, atom: Atom, value: Value) {
    if vm.is_hidden_global_atom(atom) && !vm.hidden_globals_allowed() { return; }
    if !is_lexical_global(vm, atom) { cache_global_write(vm, atom, value); }
}
/// Follows a `defineProperty` on the global object. A plain write reports its value, but this can
/// also turn the property into a getter, which every read of the name has to call.
pub(crate) fn sync_global_definition(vm: &mut Vm, id: crate::value::ObjectId, atom: Atom) {
    // A proxy decides for itself what a definition does, and it has no properties to read back.
    let global = vm.global_object == Some(id) && vm.heap.kind_of(id) != ObjectKind::Proxy;
    if !global || vm.is_hidden_global_atom(atom) || is_lexical_global(vm, atom) {
        return;
    }
    match property::own_private(vm, id, atom) {
        Some((flags, value, _)) if !flags.is_accessor() => vm.declare_global(atom, value, true),
        _ => clear_global_identifier(vm, atom),
    }
}
/// Keeps a binding for a written global, except when the value went to the page's window or to a
/// setter. A read then has to ask again, because either can answer with something else.
fn cache_global_write(vm: &mut Vm, atom: Atom, value: Value) {
    let elsewhere = vm.global_object.is_some_and(|global| {
        property::is_window_backed(vm, global, atom)
            || property::own_private(vm, global, atom)
                .is_some_and(|(flags, _, _)| flags.is_accessor())
    });
    if elsewhere {
        clear_global_identifier(vm, atom);
    } else {
        vm.declare_global(atom, value, true);
    }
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
fn make_eval_closure(
    vm: &mut Vm,
    chunk: ChunkId,
    frame_index: usize,
    source: u8,
) -> Result<Value, JsError> {
    let frame = vm.frames[frame_index];
    let descriptors = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .map(|body| body.upvalues.clone())
        .unwrap_or_default();
    let env = with_env::source_node(vm, frame.reg_base as usize, source).and_then(Value::as_object);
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
        env,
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
    let spread = args.b1() & 2 != 0;
    let spread_values = if spread {
        match iter::spread_arguments(vm, host, base, args.reg0() + 2, args.b0()) {
            Ok(values) => Some(values),
            Err(error) => return error_outcome(vm, instr_pc, error),
        }
    } else {
        None
    };
    let callee = read_reg(vm, base, args.reg0());
    if !is_intrinsic_eval(vm, callee) {
        if let Some(values) = spread_values {
            let receiver = read_reg(vm, base, args.reg0().saturating_add(1));
            return match vm.call_value(callee, receiver, &values, host) {
                Ok(value) => {
                    set_dest(vm, base + usize::from(args.reg0()), value);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            };
        }
        let outcome = call::call_ic(vm, host, args.reg0(), args.b0(), instr_pc, instr_pc + 2);
        return match outcome {
            CallOutcome::Pushed => ExtOutcome::Pushed,
            CallOutcome::Value(_) => ExtOutcome::Continue,
            CallOutcome::Caught => ExtOutcome::Caught,
            CallOutcome::Unhandled => ExtOutcome::Unhandled,
        };
    }
    let window = usize::from(args.reg0());
    let source_reg = (args.arg0 >> 8) as u8;
    let arg = if spread {
        spread_values
            .and_then(|values| values.first().copied())
            .unwrap_or(Value::UNDEFINED)
    } else if args.b0() == 0 {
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
    let (source, decode_surrogates) =
        crate::parser::parser_source(&vm.heap.strings.code_units(source_id));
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
        let frame_index = vm.frames.len() - 1;
        let eval_scope = parse_eval_scope(vm, frame.chunk, args.atom_hi16());
        let new_target = vm.atoms.intern("new.target");
        let private_names: Vec<String> = eval_scope
            .bindings
            .iter()
            .filter_map(|binding| vm.atoms.resolve(binding.atom))
            .filter_map(|name| name.strip_prefix("\0#").map(str::to_owned))
            .collect();
        let privates = private_names
            .into_iter()
            .map(|name| vm.atoms.intern(&name))
            .collect();
        let class_init = args.b1() & 1 != 0;
        let rules = crate::parser::EvalRules {
            allow_super: upvalue::closure_home(vm, frame.closure).is_some(),
            allow_new_target: eval_scope.bindings.iter().any(|b| b.atom == new_target),
            class_init,
            privates,
            decode_surrogates,
            proposals: vm.proposals,
        };
        let mut program = crate::parser::parse_direct_eval(&source, &mut vm.atoms, strict, rules)?;
        if !program.strict && eval_scope.script {
            let declared = program.eval_declared_names();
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
        let chunk = program
            .compile_direct_eval(
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
                &eval_scope,
                class_init,
            )
            .map_err(crate::parser::PError::into_inner)?;
        let closure = make_eval_closure(vm, chunk, frame_index, source_reg)?;
        let this = vm
            .regs
            .get(frame.reg_base as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        vm.call_value(closure, this, &[], host)
    })();
    match result {
        Ok(value) => {
            set_dest(vm, base + window, value);
            ExtOutcome::Continue
        }
        Err(error) => error_outcome(vm, instr_pc, error),
    }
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
        assert_eq!(
            eval_fresh(
                "Object.defineProperty(globalThis, 'g', { get() { return 7 }, set() {} }); \
                 g = 1; globalThis.g = 2; [g, globalThis.g].join()"
            )
            .expect("write to a global setter"),
            "7,7"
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
    fn eval_preserves_placeholders_and_lone_surrogates() {
        let high = "\u{10F800}";
        let placeholder = "\u{10F000}";
        assert_eq!(
            eval_fresh(&format!(
                "'{high}'.length + ':' + ('{high}' === String.fromCodePoint(0x10F800))"
            ))
            .expect("string literal"),
            "2:true"
        );
        assert_eq!(
            eval_fresh(&format!("/{high}/.source === '{high}'")).expect("regexp literal"),
            "true"
        );
        assert_eq!(
            eval_fresh(&format!(
                "'{placeholder}' === String.fromCodePoint(0x10F000)"
            ))
            .expect("placeholder string"),
            "true"
        );
        assert_eq!(
            eval_fresh(&format!("/{placeholder}/.source === '{placeholder}'"))
                .expect("placeholder regexp"),
            "true"
        );
        assert_eq!(
            eval_fresh(
                r#"var c=String.fromCodePoint(0x10F800); [eval("'"+c+"'")===c, eval("/"+c+"/").source===c].join("|")"#
            )
            .expect("eval placeholder text"),
            "true|true"
        );
        assert_eq!(
            eval_fresh(
                r#"var s=String.fromCharCode(0xD800); [eval("'"+s+"'").charCodeAt(0), eval("'"+s+"'")===s, eval("`"+s+"`")===s, eval("((x)=>x.raw[0])`"+s+"`")===s].join("|")"#
            )
            .expect("eval lone surrogate"),
            "55296|true|true|true"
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
