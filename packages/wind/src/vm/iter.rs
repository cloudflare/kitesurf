// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator protocol records and cached for-in enumerators.

use crate::atom::Atom;
use crate::builtins::generator::GENERATOR_PROTO_GLOBAL;
use crate::builtins::symbol::{SYMBOL_ASYNC_ITERATOR, SYMBOL_ITERATOR};
use crate::compiler::bytecode::{ChunkFlags, YIELD_RETURN_PATH};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, GeneratorData, GeneratorState, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, SymbolId, Value};

use super::{
    CallFrame, CallFrameCold, ExtOutcome, FRAME_HAS_COLD, FRAME_IS_GENERATOR, FRAME_IS_GUARDED,
    FRAME_IS_INVOKE, FRAME_IS_STRICT, OpResult, RunStep, Vm, ops, property, property_cold,
};

/// One live iterator record identified by an internal integer token.
#[derive(Clone)]
#[rustfmt::skip]
pub(crate) enum IteratorState {
    Array { target: ObjectId, index: u32 },
    String { id: StringId, index: u32 },
    Keys { keys: Vec<Value>, index: u32 },
    Protocol { iterator: Value, next: Value },
    Done,
}

#[rustfmt::skip]
fn type_error(message: &str) -> JsError { JsError::new(ErrorKind::TypeError, message) }
#[rustfmt::skip]
fn iterator_atom() -> Atom { Atom::from_symbol(SYMBOL_ITERATOR) }
const ITER_ROOT_SLOT: SymbolId = SymbolId(27);
#[rustfmt::skip]
fn state_root_values(state: &IteratorState) -> Vec<Value> {
    match state {
        IteratorState::Array { target, .. } => vec![Value::from_object(*target)],
        IteratorState::String { id, .. } => vec![Value::from_string(*id)],
        IteratorState::Keys { keys, .. } => keys.clone(),
        IteratorState::Protocol { iterator, next } => vec![*iterator, *next],
        IteratorState::Done => Vec::new(),
    }
}
mod async_fn;
mod async_gen;
mod delegate;
mod protocol;
use delegate::{decode_await, encode_await, DelegatePhase};
pub(crate) use protocol::get_iterator;
use protocol::iterator_pair;
pub(crate) use protocol::protocol_step;

fn push_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: IteratorState,
) -> Result<Value, JsError> {
    let base = vm.enter_roots();
    let values = state_root_values(&state);
    for &value in &values {
        vm.root_temp(value);
    }
    let outcome = (|| -> Result<Value, JsError> {
        let atom = Atom::from_symbol(ITER_ROOT_SLOT);
        let store = match vm.global_binding(atom).map(|binding| binding.value) {
            Some(value) if value.is_object() => value,
            _ => {
                let created = array_from_values(vm, &[]);
                vm.root_temp(created);
                vm.declare_global(atom, created, true);
                created
            }
        };
        vm.root_temp(store);
        let payload = array_from_values(vm, &values);
        vm.root_temp(payload);
        let reused = vm.iterators.iter().position(|slot| {
            slot.as_ref()
                .is_none_or(|s| matches!(s, IteratorState::Done))
        });
        let index = reused.unwrap_or(vm.iterators.len());
        property::set_element(
            vm,
            host,
            store,
            Value::from_i32(index as i32),
            payload,
            false,
        )?;
        if reused.is_some() {
            vm.iterators[index] = Some(state);
        } else {
            vm.iterators.push(Some(state));
        }
        Ok(Value::from_i32(index as i32))
    })();
    vm.exit_roots(base);
    outcome
}

fn token_index(token: Value) -> Option<usize> {
    token.as_i32().and_then(|index| usize::try_from(index).ok())
}

fn state_at_mut(vm: &mut Vm, token: Value) -> Option<&mut IteratorState> {
    let index = token_index(token)?;
    vm.iterators.get_mut(index)?.as_mut()
}

/// Creates an iterator over arrays, strings, or object keys.
pub(crate) fn get_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    instr_pc: u32,
) -> Result<Value, JsError> {
    if let Some(id) = source.as_string() {
        return push_state(vm, host, IteratorState::String { id, index: 0 });
    }
    let Some(id) = source.as_object() else {
        return Err(type_error("value is not iterable"));
    };
    if let Some((iterator, next)) = iterator_pair(vm, host, source)? {
        return push_state(vm, host, IteratorState::Protocol { iterator, next });
    }
    let next_atom = vm.atoms.intern("next");
    let next = property::get_property(vm, host, source, next_atom)?;
    if property::is_callable(vm, next) {
        return push_state(
            vm,
            host,
            IteratorState::Protocol {
                iterator: source,
                next,
            },
        );
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array || header.elements.is_some() {
        return push_state(
            vm,
            host,
            IteratorState::Array {
                target: id,
                index: 0,
            },
        );
    }
    let keys = property::own_enumerable_keys(vm, host, source)?;
    let _ = instr_pc;
    push_state(vm, host, IteratorState::Keys { keys, index: 0 })
}

/// Starts a for-in enumerator over own and inherited enumerable keys.
#[rustfmt::skip]
pub(crate) fn for_in_start(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value, _instr_pc: u32) -> Result<Value, JsError> {
    let boxed = !source.is_object() && !source.is_nullish();
    let source = if boxed { crate::builtins::number::box_primitive(vm, host, source)? } else { source };
    let base = vm.enter_roots(); vm.root_temp(source);
    let outcome = (|| -> Result<Value, JsError> {
        let (mut keys, mut seen): (Vec<Value>, std::collections::HashSet<Atom>) = (Vec::new(), Default::default()); let mut current = source;
        for _ in 0..256 {
            let own_keys = match current.as_object() { Some(id) if vm.heap.header(id).kind == ObjectKind::Host => { let handle = vm.heap.header(id).host_handle(); host.host_own_keys(vm, handle)? }, Some(_) => super::own_property_keys(vm, host, current)?, None => Vec::new() }; for &key in &own_keys { vm.root_temp(key); }
            for &key in &own_keys { if !key.is_string() { continue; } let Some(id) = key.as_string() else { continue }; let text = vm.heap.strings.to_rust_string_lossy(id); let atom = vm.atoms.intern(&text);
                if !seen.insert(atom) { continue; }
                if let Some(desc) = property_cold::get_own_property_desc(vm, host, current, key)? && desc.enumerable == Some(true) { keys.push(key); }
            }
            let Some(id) = current.as_object() else { break }; let header = vm.heap.header(id);
            let next = if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY { crate::builtins::proxy::proxy_get_prototype_of(vm, host, id)? } else if header.kind == ObjectKind::Host { host.host_get_proto(vm, header.host_handle())? } else { header.proto };
            let Some(next) = next else { break }; current = Value::from_object(next); vm.root_temp(current);
        }
        keys.splice(0..0, [source, Value::from_i32(FOR_IN_KEYS as i32)]);
        Ok(array_from_values(vm, &keys))
    })();
    vm.exit_roots(base); outcome
}

// A for-in loop keeps the object, the position of the next key, and the keys in one array that
// only its register refers to. However the loop is left, nothing has to release it.
const FOR_IN_CURSOR: u32 = 1;
const FOR_IN_KEYS: u32 = 2;

fn for_in_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: ObjectId,
) -> Result<(Value, bool), JsError> {
    let invalid = || JsError::new(ErrorKind::InternalError, "invalid for-in state");
    let elements = vm.heap.header(state).elements.ok_or_else(invalid)?;
    let read = |vm: &Vm, index: u32| vm.heap.elements.get_elem(elements, index);
    let target = read(vm, 0).ok_or_else(invalid)?;
    let cursor = read(vm, FOR_IN_CURSOR).and_then(Value::as_i32);
    let mut cursor = cursor.ok_or_else(invalid)? as u32;
    while let Some(key) = read(vm, cursor) {
        cursor += 1;
        let Some(id) = key.as_string() else {
            continue;
        };
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let atom = vm.atoms.intern(&text);
        // The body may have deleted a key that the loop has not reached yet.
        // The specification says that such a key must not be visited.
        if property_cold::has_property_full(vm, host, target, atom)? {
            let position = Value::from_i32(cursor as i32);
            vm.heap.elements.set_elem(elements, FOR_IN_CURSOR, position);
            return Ok((key, false));
        }
    }
    Ok((Value::UNDEFINED, true))
}

/// Advances an iterator, returning `(value, done)`.
pub(crate) fn iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    token: Value,
) -> Result<(Value, bool), JsError> {
    if let Some(state) = token.as_object() {
        return for_in_next(vm, host, state);
    }
    let Some(state) = state_at_mut(vm, token) else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "invalid iterator token",
        ));
    };
    match state {
        IteratorState::Done => Ok((Value::UNDEFINED, true)),
        IteratorState::Array { target, index } => {
            let target = *target;
            let mut cursor = *index;
            let length = property::array_length(vm, target);
            while cursor < length {
                let key = Value::from_i32(cursor as i32);
                let value = property::get_element(vm, host, Value::from_object(target), key)?;
                cursor += 1;
                let is_hole = !crate::vm::arguments::is_mapped(vm, target, cursor - 1)
                    && vm
                        .heap
                        .header(target)
                        .elements
                        .and_then(|elements| vm.heap.elements.get_elem(elements, cursor - 1))
                        .is_some_and(|value| value.is_empty());
                if is_hole {
                    continue;
                }
                if let Some(IteratorState::Array { index, .. }) = state_at_mut(vm, token) {
                    *index = cursor;
                }
                return Ok((value, false));
            }
            finish_state(vm, token);
            Ok((Value::UNDEFINED, true))
        }
        IteratorState::String { id, index } => {
            let id = *id;
            let cursor = *index;
            let Some((piece, next_cursor)) = vm.heap.strings.next_code_point(id, cursor) else {
                finish_state(vm, token);
                return Ok((Value::UNDEFINED, true));
            };
            if let Some(IteratorState::String { index, .. }) = state_at_mut(vm, token) {
                *index = next_cursor;
            }
            Ok((Value::from_string(piece), false))
        }
        IteratorState::Protocol { iterator, next } => {
            let iterator = *iterator;
            let next = *next;
            let (value, done) = protocol_step(vm, host, iterator, next)?;
            if done {
                finish_state(vm, token);
            }
            Ok((value, done))
        }
        IteratorState::Keys { keys, index } => {
            let cursor = *index;
            let Some(&value) = keys.get(cursor as usize) else {
                finish_state(vm, token);
                return Ok((Value::UNDEFINED, true));
            };
            if let Some(IteratorState::Keys { index, .. }) = state_at_mut(vm, token) {
                *index = cursor + 1;
            }
            Ok((value, false))
        }
    }
}

fn finish_state(vm: &mut Vm, token: Value) {
    if let Some(state) = state_at_mut(vm, token) {
        *state = IteratorState::Done;
    }
}

/// Marks an iterator token closed.
pub(crate) fn iter_close(vm: &mut Vm, token: Value) {
    if let Some(index) = token_index(token)
        && let Some(slot) = vm.iterators.get_mut(index)
    {
        *slot = Some(IteratorState::Done);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct IterSite {
    pub base: usize,
    pub val_reg: u8,
    pub iter_reg: u8,
    pub payload: u32,
    pub instr_pc: u32,
}

pub(crate) fn iter_next_register(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    site: IterSite,
    pc: &mut u32,
) -> Result<(), JsError> {
    let token = vm
        .regs
        .get(site.base + usize::from(site.iter_reg))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let (value, done) = iter_next(vm, host, token)?;
    if done {
        *pc = (i64::from(site.instr_pc) + 2 + super::sign_extend_24(site.payload)) as u32;
    } else if let Some(slot) = vm.regs.get_mut(site.base + usize::from(site.val_reg)) {
        *slot = value;
    }
    Ok(())
}

#[path = "iter_gen.rs"]
mod iter_gen;
pub(crate) use iter_gen::{
    array_from_values, collect_window_values, spread_arguments, template_concat_values,
};

#[rustfmt::skip] mod gen_impl {
use super::*;

pub(super) const GEN_META: usize = 10;
const META_CLOSURE: usize = 0; const META_ARGC: usize = 1; const META_PC: usize = 2; const META_REG: usize = 3;
pub(super) const META_YIELDED: usize = 4; pub(super) const META_DELEGATE: usize = 5; pub(super) const META_NEXT: usize = 6; pub(super) const META_YIELDSTAR: usize = 7; pub(super) const META_INITIAL: usize = 8; pub(super) const META_AWAIT: usize = 9;
const HIDDEN_ASYNC_PROTO: &str = "__ks_async_gen_proto";

/// Returns whether the top call frame is a suspendable async function frame.
pub(crate) fn is_async_fn_frame(vm: &Vm) -> bool {
    let Some(frame) = vm.frames.last().copied() else { return false; };
    if !frame.has_flag(FRAME_IS_GENERATOR) { return false; }
    vm.chunks.get(frame.chunk).and_then(|e| e.as_resident()).is_some_and(|b| {
        b.flags.has(ChunkFlags::ASYNC) && !b.flags.has(ChunkFlags::GENERATOR)
    })
}
/// Returns whether the top call frame is an async generator frame.
pub(crate) fn is_async_gen_frame(vm: &Vm) -> bool {
    let Some(frame) = vm.frames.last().copied() else { return false; };
    if !frame.has_flag(FRAME_IS_GENERATOR) { return false; }
    vm.chunks.get(frame.chunk).and_then(|e| e.as_resident()).is_some_and(|b| b.flags.has(ChunkFlags::ASYNC) && b.flags.has(ChunkFlags::GENERATOR))
}

const HIDDEN_TRY_GET: &str = "__ks_try_get";
#[derive(Clone, Copy)]
pub(super) struct GenMeta { pub(super) pc: u32, pub(super) reg: u16, pub(super) yielded: Value, pub(super) delegate: Value, pub(super) next: Value, pub(super) yieldstar: bool, pub(super) initial: bool, pub(super) awaiting: bool, pub(super) phase: DelegatePhase }
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GenOp { Next, Return, Throw }
pub(super) enum StepError { Thrown(Value), Error(JsError) }
pub(super) enum Delegation { Yield(Value), CompleteReturn(Value), ResumeBody(Value), Await { phase: DelegatePhase, value: Value } }
pub(super) enum StepResult { Done(Value), Yield(Value), Raw(Value) }
enum GenRun { Return(Value), Throw(Value), Error(JsError) }
/// Where a resumed body stopped. What it yielded stays in the frame, because callers differ
/// in what they make of it: generators build a result object, async functions subscribe.
pub(super) enum Ran { Suspended, Returned(Value), Thrown(Value) }

fn hidden_global(vm: &mut Vm, name: &str) -> Option<Value> { let atom = vm.atoms.intern(name); vm.global_binding(atom).map(|b| b.value) }
fn chunk_is_async(vm: &Vm, chunk: ChunkId) -> bool { vm.chunks.get(chunk).and_then(|e| e.as_resident()).is_some_and(|b| b.flags.has(ChunkFlags::ASYNC)) }
pub(super) fn chunk_max_regs(vm: &Vm, chunk: ChunkId) -> usize { vm.chunks.get(chunk).and_then(|e| e.as_resident()).map_or(1, |b| usize::from(b.max_regs).max(1)) }
pub(super) fn bool_value(value: bool) -> Value { if value { Value::TRUE } else { Value::FALSE } }
fn saved_get(saved: &[Value], index: usize) -> Value { saved.get(index).copied().unwrap_or(Value::UNDEFINED) }
fn saved_argc(saved: &[Value]) -> u16 { saved_get(saved, META_ARGC).as_i32().unwrap_or(0).clamp(0, 65535) as u16 }

fn encode_saved(closure: ObjectId, argc: u16, meta: GenMeta, regs: &[Value]) -> Vec<Value> {
    let mut saved = Vec::with_capacity(GEN_META + regs.len());
    push_meta(&mut saved, closure, argc, meta);
    saved.extend_from_slice(regs); saved
}
fn push_meta(saved: &mut Vec<Value>, closure: ObjectId, argc: u16, meta: GenMeta) {
    saved.extend([Value::from_object(closure), Value::from_i32(i32::from(argc)), Value::from_i32(meta.pc as i32), Value::from_i32(i32::from(meta.reg)), meta.yielded, meta.delegate, meta.next, bool_value(meta.yieldstar), bool_value(meta.initial), encode_await(meta.phase, meta.awaiting)]);
}
/// Moves the yielded value out of a suspended frame, which must not keep it alive: a frame
/// can wait for much longer than anything else needs the value it waits for.
pub(super) fn take_yielded(vm: &mut Vm, payload: u32) -> Value {
    let Some(mut data) = vm.heap.generators.get_raw_mut_same_bytes(payload) else { return Value::UNDEFINED; };
    data.saved.get_mut(META_YIELDED).map(core::mem::take).unwrap_or_default()
}
pub(super) fn saved_meta(saved: &[Value]) -> GenMeta {
    let (awaiting, phase) = decode_await(saved_get(saved, META_AWAIT));
    GenMeta { pc: saved_get(saved, META_PC).as_i32().unwrap_or(0).max(0) as u32, reg: saved_get(saved, META_REG).as_i32().unwrap_or(0) as u16, yielded: saved_get(saved, META_YIELDED), delegate: saved_get(saved, META_DELEGATE), next: saved_get(saved, META_NEXT), yieldstar: saved_get(saved, META_YIELDSTAR).as_bool().unwrap_or(false), initial: saved_get(saved, META_INITIAL).as_bool().unwrap_or(false), awaiting, phase }
}
fn set_saved_slot(vm: &mut Vm, payload: u32, index: usize, value: Value) {
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        if data.saved.len() < GEN_META { data.saved.resize(GEN_META, Value::UNDEFINED); }
        data.saved[index] = value;
    }
}
fn is_default_function_proto(vm: &mut Vm, closure: ObjectId, proto_id: ObjectId) -> bool {
    let header = vm.heap.header(proto_id);
    if header.shape == ShapeId::DICT || header.proto != vm.intrinsics.object_proto { return false; }
    let atom = vm.atoms.intern("constructor");
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else { return false; };
    !slot.flags.is_accessor() && property::read_own_slot(vm, proto_id, header, slot.offset).as_object() == Some(closure)
}
fn generator_object_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, closure: ObjectId) -> Result<Option<ObjectId>, JsError> {
    let shared = { let a = vm.atoms.intern(GENERATOR_PROTO_GLOBAL); vm.global_binding(a).and_then(|b| b.value.as_object()) };
    let value = property::get_property(vm, host, Value::from_object(closure), vm.atom_prototype)?;
    let Some(proto_id) = value.as_object() else { return Ok(shared); };
    if let Some(shared_id) = shared && proto_id != shared_id && is_default_function_proto(vm, closure, proto_id) {
        let mut header = vm.heap.header(proto_id); header.proto = Some(shared_id);
        vm.heap.set_header(proto_id, &header); vm.heap.shapes.bump_proto_for_object(proto_id);
    }
    Ok(Some(proto_id))
}
pub(super) fn create_generator(vm: &mut Vm, closure: ObjectId, argc: u16, meta: GenMeta, state: GeneratorState, regs: &[Value], proto_override: Option<ObjectId>) -> Result<Value, JsError> {
    let saved = encode_saved(closure, argc, meta, regs);
    let base = vm.enter_roots(); vm.root_temp(Value::from_object(closure));
    for &value in &saved { vm.root_temp(value); }
    let mut header = ObjHeader::new(ObjectKind::Generator); header.shape = ShapeId::EMPTY; header.proto = proto_override.or(vm.intrinsics.object_proto);
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    let value = Value::from_object(id); vm.root_temp(value);
    let gen_raw = vm.heap.generators.alloc_raw(GeneratorData {
        state,
        saved,
        saved_upvalues: Vec::new(),
        queue: None,
    });
    let mut patched = vm.heap.header(id); patched.payload = u64::from(gen_raw); vm.heap.set_header(id, &patched);
    vm.exit_roots(base); Ok(value)
}

fn patch_generator_proto(vm: &mut Vm, gen_id: ObjectId, proto: Option<ObjectId>) {
    let mut header = vm.heap.header(gen_id); header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.set_header(gen_id, &header); vm.heap.shapes.bump_proto_for_object(gen_id);
}
fn async_generator_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, closure: ObjectId) -> Option<ObjectId> {
    let shared = hidden_global(vm, HIDDEN_ASYNC_PROTO).and_then(Value::as_object);
    let own = property::get_property(vm, host, Value::from_object(closure), vm.atom_prototype).ok().and_then(Value::as_object);
    let Some(proto_id) = own else { return shared; };
    if let Some(shared) = shared { let mut h = vm.heap.header(proto_id);
        if h.proto == vm.intrinsics.object_proto { h.proto = Some(shared); vm.heap.set_header(proto_id, &h); vm.heap.shapes.bump_proto_for_object(proto_id); }
    }
    own
}
fn create_generator_for_call(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, closure: ObjectId, argc: u16, meta: GenMeta, state: GeneratorState, regs: &[Value]) -> Result<Value, JsError> {
    let header = vm.heap.header(closure);
    let async_gen = vm.heap.closures.get_raw(header.payload as u32).and_then(|d| d.chunk).is_some_and(|chunk| chunk_is_async(vm, chunk));
    if async_gen {
        let proto = async_generator_proto(vm, host, closure);
        let generator_value = create_generator(vm, closure, argc, meta, state, regs, proto)?;
        return Ok(async_gen::make_async(vm, generator_value));
    }
    let proto = generator_object_proto(vm, host, closure)?;
    create_generator(vm, closure, argc, meta, state, regs, proto)
}
pub(super) fn empty_meta(pc: u32) -> GenMeta { GenMeta { pc, reg: 0, yielded: Value::UNDEFINED, delegate: Value::UNDEFINED, next: Value::UNDEFINED, yieldstar: false, initial: false, awaiting: false, phase: DelegatePhase::None } }

/// Creates a suspended-start generator object after evaluating its parameter prologue.
pub(crate) fn create_suspended_generator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, closure: ObjectId, this: Value, args: &[Value], argc: u16, guarded: bool) -> Result<Value, JsError> {
    let header = vm.heap.header(closure);
    let chunk = vm.heap.closures.get_raw(header.payload as u32).and_then(|d| d.chunk).ok_or_else(|| JsError::new(ErrorKind::InternalError, "closure has no chunk"))?;
    let max_regs = chunk_max_regs(vm, chunk).max(args.len() + 1);
    let mut regs = vec![Value::UNDEFINED; max_regs];
    regs[0] = this;
    for (index, &arg) in args.iter().enumerate() { regs[index + 1] = arg; }
    let async_gen = chunk_is_async(vm, chunk);
    let (prologue_end, code_len) = {
        let body = vm.chunks.get(chunk).and_then(|e| e.as_resident()).ok_or_else(|| JsError::new(ErrorKind::InternalError, "generator chunk is not resident"))?;
        (super::iter_gen::prologue_end_pc(body), body.code.len())
    };
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(closure)); vm.root_temp(this);
    for &arg in args { vm.root_temp(arg); }
    let outcome = (|| -> Result<Value, JsError> {
        if prologue_end == 0 {
            return create_generator_for_call(vm, host, closure, argc, empty_meta(0), GeneratorState::SuspendedStart, &regs);
        }
        if prologue_end >= code_len {
            super::iter_gen::run_prologue_frame(vm, host, closure, chunk, None, this, args, guarded)?;
            return create_generator_for_call(vm, host, closure, argc, empty_meta(0), GeneratorState::Completed, &regs);
        }
        let gen_value = create_generator(vm, closure, argc, empty_meta(prologue_end as u32), GeneratorState::SuspendedStart, &regs, None)?;
        let gen_id = gen_value.as_object().ok_or_else(|| JsError::new(ErrorKind::InternalError, "generator value is not an object"))?;
        vm.root_temp(gen_value);
        let prologue_chunk = super::iter_gen::cached_prologue_chunk(vm, host, chunk, prologue_end)?;
        super::iter_gen::run_prologue_frame(vm, host, closure, prologue_chunk, Some(gen_id), this, args, guarded)?;
        if async_gen {
            let proto = async_generator_proto(vm, host, closure);
            patch_generator_proto(vm, gen_id, proto);
            return Ok(async_gen::make_async(vm, gen_value));
        }
        let proto = generator_object_proto(vm, host, closure)?;
        patch_generator_proto(vm, gen_id, proto);
        Ok(gen_value)
    })();
    vm.exit_roots(base);
    outcome
}
fn generate_saved_regs(vm: &Vm, frame: CallFrame) -> Vec<Value> {
    let count = chunk_max_regs(vm, frame.chunk).max(usize::from(frame.argc) + 1);
    let mut saved = vec![Value::UNDEFINED; count]; let base = frame.reg_base as usize;
    for (offset, slot) in saved.iter_mut().enumerate() { *slot = vm.regs.get(base + offset).copied().unwrap_or(Value::UNDEFINED); }
    saved
}
fn suspend_generator(vm: &mut Vm, frame: CallFrame, gen_id: ObjectId, meta: GenMeta) -> ExtOutcome {
    let payload = vm.heap.header(gen_id).payload as u32;
    let mut saved = vm.heap.generators.get_raw_mut(payload).map(|mut data| core::mem::take(&mut data.saved)).unwrap_or_default();
    saved.clear(); push_meta(&mut saved, frame.closure, frame.argc, meta);
    let start = (frame.reg_base as usize).min(vm.regs.len());
    let count = chunk_max_regs(vm, frame.chunk).max(usize::from(frame.argc) + 1);
    saved.extend_from_slice(&vm.regs[start..(start + count).min(vm.regs.len())]);
    saved.resize(GEN_META + count, Value::UNDEFINED);
    let saved_upvalues = crate::vm::upvalue::suspend_upvalues(vm, frame.reg_base);
    // A closure can overwrite a captured variable while the frame waits. The cell has the
    // current value then, and a copy here would only keep the old one alive.
    for &(offset, _) in &saved_upvalues { if let Some(slot) = saved.get_mut(GEN_META + usize::from(offset)) { *slot = Value::UNDEFINED; } }
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::SuspendedYield;
        data.saved = saved;
        data.saved_upvalues = saved_upvalues;
    }
    crate::vm::call::pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        let top = crate::vm::call::caller_top(vm, caller);
        crate::vm::call::restore_regs(vm, top);
    }
    ExtOutcome::Unhandled
}

fn hidden_call(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, args: &[Value]) -> Result<Result<Value, Value>, JsError> {
    let Some(func) = hidden_global(vm, name) else { return Err(JsError::new(ErrorKind::InternalError, "generator helper missing")); };
    let base = vm.enter_roots(); vm.root_temp(func);
    for &arg in args { vm.root_temp(arg); }
    let outcome = match vm.call_value(func, Value::UNDEFINED, args, host) {
        Ok(pair) => {
            vm.root_temp(pair);
            match (property::get_element(vm, host, pair, Value::from_i32(0)), property::get_element(vm, host, pair, Value::from_i32(1))) {
                (Ok(flag), Ok(value)) if flag.as_bool() == Some(true) => Ok(Ok(value)), (Ok(_), Ok(value)) => Ok(Err(value)),
                (Err(error), _) | (_, Err(error)) => Err(error),
            }
        }
        Err(error) => Err(error),
    };
    vm.exit_roots(base); outcome
}
pub(super) fn user_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, key: Value) -> Result<Value, StepError> {
    let base = vm.enter_roots(); vm.root_temp(obj); vm.root_temp(key);
    let outcome = match hidden_call(vm, host, HIDDEN_TRY_GET, &[obj, key]) {
        Ok(Ok(value)) => Ok(value), Ok(Err(value)) => Err(StepError::Thrown(value)), Err(error) => Err(StepError::Error(error)),
    };
    vm.exit_roots(base); outcome
}
pub(super) fn user_call(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callee: Value, this: Value, args: &[Value]) -> Result<Value, StepError> {
    match vm.call_value(callee, this, args, host) {
        Ok(value) => Ok(value),
        Err(error) => match vm.take_thrown_value(&error) {
            Some(thrown) => Err(StepError::Thrown(thrown)),
            None => Err(StepError::Error(error)),
        },
    }
}

fn async_from_sync(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value, next: Value) -> Result<Value, JsError> {
    let Some(create) = hidden_global(vm, "\0ks_async_from_sync_create") else {
        return Err(JsError::new(ErrorKind::InternalError, "async from sync helper missing"));
    };
    let base = vm.enter_roots();
    vm.root_temp(create);
    vm.root_temp(iterator);
    vm.root_temp(next);
    let outcome = vm.call_value(create, Value::UNDEFINED, &[iterator, next], host);
    vm.exit_roots(base);
    outcome
}

fn iterator_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value) -> Result<Value, StepError> {
    let base = vm.enter_roots(); vm.root_temp(iterator);
    let outcome = (|| -> Result<Value, StepError> {
        let key = crate::builtins::sval(vm, "next");
        let next = user_get(vm, host, iterator, key)?;
        if !property::is_callable(vm, next) { return Err(StepError::Error(type_error("iterator next is not a function"))); }
        Ok(next)
    })();
    vm.exit_roots(base); outcome
}

pub(super) fn iterator_from(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, async_gen: bool) -> Result<(Value, Value), StepError> {
    if async_gen {
        let method = user_get(vm, host, value, Value::from_symbol(SYMBOL_ASYNC_ITERATOR))?;
        if !method.is_undefined() && !method.is_null() {
            if !property::is_callable(vm, method) { return Err(StepError::Error(type_error("@@asyncIterator is not callable"))); }
            let iterator = user_call(vm, host, method, value, &[])?;
            if !iterator.is_object() { return Err(StepError::Error(type_error("iterator is not an object"))); }
            let next = iterator_next(vm, host, iterator)?;
            return Ok((iterator, next));
        }
    }
    let method = user_get(vm, host, value, Value::from_symbol(SYMBOL_ITERATOR))?;
    if method.is_undefined() || method.is_null() { return Err(StepError::Error(type_error("value is not iterable"))); }
    if !property::is_callable(vm, method) { return Err(StepError::Error(type_error("@@iterator is not callable"))); }
    let iterator = user_call(vm, host, method, value, &[])?;
    if !iterator.is_object() { return Err(StepError::Error(type_error("iterator is not an object"))); }
    let next = iterator_next(vm, host, iterator)?;
    if async_gen {
        let wrapper = async_from_sync(vm, host, iterator, next).map_err(StepError::Error)?;
        let wrapper_next = iterator_next(vm, host, wrapper)?;
        return Ok((wrapper, wrapper_next));
    }
    Ok((iterator, next))
}

fn step_result(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, result: Value) -> Result<StepResult, StepError> {
    let base = vm.enter_roots(); vm.root_temp(result);
    let outcome = (|| -> Result<StepResult, StepError> {
        if !result.is_object() { return Err(StepError::Error(type_error("iterator result is not an object"))); }
        let done_key = crate::builtins::sval(vm, "done");
        let done = user_get(vm, host, result, done_key)?;
        if ops::to_boolean(vm, done) {
            let value_key = crate::builtins::sval(vm, "value");
            let value = user_get(vm, host, result, value_key)?;
            return Ok(StepResult::Done(value));
        }
        Ok(StepResult::Raw(result))
    })();
    vm.exit_roots(base); outcome
}

enum StartDelegation { Done(Value), Yield { iterator: Value, next: Value, result: Value } }

fn start_delegation(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<StartDelegation, StepError> {
    let (iterator, next) = iterator_from(vm, host, value, false)?;
    let base = vm.enter_roots(); vm.root_temp(iterator); vm.root_temp(next);
    let outcome = (|| {
        let result = user_call(vm, host, next, iterator, &[Value::UNDEFINED])?; vm.root_temp(result);
        match step_result(vm, host, result)? {
            StepResult::Done(value) => Ok(StartDelegation::Done(value)),
            StepResult::Raw(result) => Ok(StartDelegation::Yield { iterator, next, result }),
            StepResult::Yield(_) => unreachable!(),
        }
    })();
    vm.exit_roots(base); outcome
}

fn raise_step_error(vm: &mut Vm, instr_pc: u32, error: StepError) -> ExtOutcome {
    let result = match error {
        StepError::Thrown(value) => crate::vm::exception::raise_throw(vm, instr_pc, value),
        StepError::Error(error) => crate::vm::exception::raise_error(vm, instr_pc, error),
    };
    match result {
        OpResult::Caught => ExtOutcome::Caught,
        _ => ExtOutcome::Unhandled,
    }
}

fn suspend_prologue(vm: &mut Vm, frame: CallFrame) -> ExtOutcome {
    let gen_id = if frame.has_cold() { vm.cold_frames.get(frame.cold_idx as usize).and_then(|c| c.dynamic_env) } else { None };
    let Some(gen_id) = gen_id else { return ExtOutcome::Unhandled; };
    let regs = generate_saved_regs(vm, frame);
    let payload = vm.heap.header(gen_id).payload as u32;
    let old = match vm.heap.generators.get_raw(payload) { Some(data) => data.saved.clone(), None => return ExtOutcome::Unhandled };
    let Some(closure_id) = saved_get(&old, META_CLOSURE).as_object() else { return ExtOutcome::Unhandled; };
    let saved = encode_saved(closure_id, saved_argc(&old), saved_meta(&old), &regs);
    let saved_upvalues = crate::vm::upvalue::suspend_upvalues(vm, frame.reg_base);
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        data.saved = saved;
        data.saved_upvalues = saved_upvalues;
    }
    crate::vm::call::pop_frame_for_unwind(vm);
    ExtOutcome::Unhandled
}

/// Handles `yield`, `yield*` and async generator `await` suspension.
pub(crate) fn handle_yield(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, dest: usize, dest_reg: u16, delegate: bool, instr_pc: u32) -> ExtOutcome {
    handle_suspend(vm, host, value, dest, dest_reg, delegate, false, instr_pc)
}

pub(crate) fn handle_await(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, dest: usize, dest_reg: u16, instr_pc: u32) -> ExtOutcome {
    handle_suspend(vm, host, value, dest, dest_reg, false, true, instr_pc)
}

#[allow(clippy::too_many_arguments)]
fn handle_suspend(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, dest: usize, dest_reg: u16, delegate: bool, awaiting: bool, instr_pc: u32) -> ExtOutcome {
    let Some(frame) = vm.frames.last().copied() else { return ExtOutcome::Unhandled; };
    if vm.chunks.get(frame.chunk).and_then(|e| e.as_resident()).is_some_and(|b| b.flags.has(super::iter_gen::PROLOGUE_CHUNK_FLAG)) { return suspend_prologue(vm, frame); }
    let async_gen = chunk_is_async(vm, frame.chunk);
    let base = vm.enter_roots(); vm.root_temp(value);
    let mut yielded = value; let mut delegate_value = Value::UNDEFINED; let mut next_value = Value::UNDEFINED; let mut yieldstar = false;
    let mut awaiting = awaiting;
    let mut phase = DelegatePhase::None;
    if delegate {
        if async_gen {
            match delegate::start_delegation_async(vm, host, value) {
                Err(error) => { vm.exit_roots(base); return raise_step_error(vm, instr_pc, error); }
                Ok((iterator, next, result)) => {
                    delegate_value = iterator; next_value = next; yielded = result; yieldstar = true; awaiting = true; phase = DelegatePhase::NextResult;
                    vm.root_temp(delegate_value); vm.root_temp(next_value); vm.root_temp(yielded);
                }
            }
        } else {
            match start_delegation(vm, host, value) {
                Err(error) => { vm.exit_roots(base); return raise_step_error(vm, instr_pc, error); }
                Ok(StartDelegation::Done(result)) => { vm.exit_roots(base); if let Some(slot) = vm.regs.get_mut(dest) { *slot = result; } return ExtOutcome::Continue; }
                Ok(StartDelegation::Yield { iterator, next, result }) => {
                    delegate_value = iterator; next_value = next; yielded = result; yieldstar = true;
                    vm.root_temp(delegate_value); vm.root_temp(next_value); vm.root_temp(yielded);
                }
            }
        }
    } else { vm.root_temp(yielded); }
    let meta = GenMeta { pc: instr_pc + 2, reg: dest_reg, yielded, delegate: delegate_value, next: next_value, yieldstar, initial: false, awaiting, phase };
    if frame.has_flag(FRAME_IS_INVOKE) && frame.has_flag(FRAME_IS_GENERATOR) {
        let gen_id = if frame.has_cold() { vm.cold_frames.get(frame.cold_idx as usize).and_then(|c| c.dynamic_env) } else { None };
        let Some(gen_id) = gen_id else { vm.exit_roots(base); return ExtOutcome::Unhandled; };
        let outcome = suspend_generator(vm, frame, gen_id, meta);
        vm.exit_roots(base); return outcome;
    }
    let regs = generate_saved_regs(vm, frame);
    let initial = GenMeta { initial: true, ..meta };
    let proto = match generator_object_proto(vm, host, frame.closure) {
        Ok(p) => p, Err(error) => { vm.exit_roots(base); return raise_step_error(vm, instr_pc, StepError::Error(error)); }
    };
    let gen_value = match create_generator(vm, frame.closure, frame.argc, initial, GeneratorState::SuspendedYield, &regs, proto) {
        Ok(v) => v, Err(error) => { vm.exit_roots(base); return raise_step_error(vm, instr_pc, StepError::Error(error)); }
    };
    let saved_upvalues = crate::vm::upvalue::suspend_upvalues(vm, frame.reg_base);
    if let Some(gen_id) = gen_value.as_object() {
        let payload = vm.heap.header(gen_id).payload as u32;
        if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) { data.saved_upvalues = saved_upvalues; }
    }
    vm.root_temp(gen_value);
    crate::vm::call::pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        let top = crate::vm::call::caller_top(vm, caller);
        crate::vm::call::restore_regs(vm, top);
        let dest = caller.reg_base as usize + usize::from(frame.ret_dst);
        if let Some(slot) = vm.regs.get_mut(dest) { *slot = gen_value; }
    }
    vm.exit_roots(base); ExtOutcome::Caught
}

pub(super) fn complete_generator(vm: &mut Vm, payload: u32) {
    if let Some(mut d) = vm.heap.generators.get_raw_mut(payload) {
        d.state = GeneratorState::Completed;
        d.saved.clear();
        d.saved_upvalues.clear();
    }
}
pub(super) fn gen_result(vm: &mut Vm, value: Value, done: bool) -> Result<Value, JsError> { property_cold::make_iter_result(vm, value, done) }
fn is_async_frame(vm: &Vm, payload: u32) -> bool { vm.heap.generators.get_raw(payload).is_some_and(|d| d.queue.is_some()) }
/// The result of a finished body. Async generators build the object only when the request
/// that it answers is settled.
fn done_result(vm: &mut Vm, payload: u32, value: Value) -> Result<Value, JsError> {
    if is_async_frame(vm, payload) { Ok(value) } else { gen_result(vm, value, true) }
}
fn saved_is_async(vm: &Vm, saved: &[Value]) -> bool {
    let Some(closure_id) = saved_get(saved, META_CLOSURE).as_object() else { return false; };
    let header = vm.heap.header(closure_id);
    let Some(chunk) = vm.heap.closures.get_raw(header.payload as u32).and_then(|d| d.chunk) else { return false; };
    chunk_is_async(vm, chunk)
}

fn delegate_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, meta: &GenMeta, op: GenOp, sent: Value, async_gen: bool) -> Result<Delegation, StepError> {
    if async_gen { return delegate::delegate_op_async(vm, host, meta, op, sent); }
    let base = vm.enter_roots();
    vm.root_temp(meta.delegate); vm.root_temp(meta.next); vm.root_temp(sent);
    let outcome = (|| {
        let (result, complete) = match op {
            GenOp::Next => (user_call(vm, host, meta.next, meta.delegate, &[sent])?, false),
            GenOp::Return => {
                let key = crate::builtins::sval(vm, "return");
                let method = user_get(vm, host, meta.delegate, key)?;
                if method.is_undefined() || method.is_null() { return Ok(Delegation::CompleteReturn(sent)); }
                (user_call(vm, host, method, meta.delegate, &[sent])?, true)
            }
            GenOp::Throw => {
                let key = crate::builtins::sval(vm, "throw");
                let method = user_get(vm, host, meta.delegate, key)?;
                if method.is_undefined() || method.is_null() {
                    let rkey = crate::builtins::sval(vm, "return"); let ret = user_get(vm, host, meta.delegate, rkey)?;
                    if !ret.is_undefined() && !ret.is_null() {
                        let r = user_call(vm, host, ret, meta.delegate, &[])?;
                        if !r.is_object() { return Err(StepError::Error(type_error("iterator return result is not an object"))); }
                    }
                    return Err(StepError::Error(type_error("iterator does not have a throw method")));
                }
                (user_call(vm, host, method, meta.delegate, &[sent])?, false)
            }
        };
        vm.root_temp(result);
        match step_result(vm, host, result)? {
            StepResult::Done(v) => Ok(if complete { Delegation::CompleteReturn(v) } else { Delegation::ResumeBody(v) }),
            StepResult::Raw(r) => Ok(Delegation::Yield(r)),
            StepResult::Yield(_) => unreachable!(),
        }
    })();
    vm.exit_roots(base); outcome
}

fn run_generator_loop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, guarded: bool) -> GenRun {
    if guarded { return run_generator_loop_inner(vm, host); }
    let Some(guard) = crate::vm::NativeCallGuard::enter(vm) else {
        crate::vm::call::pop_frame_for_unwind(vm);
        return GenRun::Error(JsError::new(
            ErrorKind::RangeError,
            crate::vm::call::ERR_MAX_STACK,
        ));
    };
    let vm = &mut *guard.vm;
    if let Some(frame) = vm.frames.last_mut() { frame.flags |= FRAME_IS_GUARDED; }
    run_generator_loop_inner(vm, host)
}
fn run_generator_loop_inner(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> GenRun {
    loop {
        match vm.run_u32(host) {
            RunStep::TierUpYield => continue,
            RunStep::Return(value) => {
                if let Some(error) = vm.pending_error.take() { vm.pending_throw = None; return GenRun::Error(error); }
                if let Some(thrown) = vm.pending_throw.take() { return GenRun::Throw(thrown); }
                return GenRun::Return(value);
            }
        }
    }
}

/// What a suspended async generator stopped for. `yield*` passes values on unchanged,
/// while an ordinary `yield` still has to await its operand.
pub(super) enum Suspension { Await, Yield, Delegated }
pub(super) fn suspension(vm: &Vm, payload: u32) -> Option<Suspension> {
    let data = vm.heap.generators.get_raw(payload).filter(|d| d.state == GeneratorState::SuspendedYield)?;
    if decode_await(saved_get(&data.saved, META_AWAIT)).0 { return Some(Suspension::Await); }
    let delegated = saved_get(&data.saved, META_YIELDSTAR).as_bool() == Some(true);
    Some(if delegated { Suspension::Delegated } else { Suspension::Yield })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_generator_body(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, gen_id: ObjectId, payload: u32, mut saved: Vec<Value>, meta: GenMeta, deliver: Option<Value>, inject: Option<StepError>, write_reg: bool, guarded: bool) -> Result<Ran, JsError> {
    let closure_id = saved_get(&saved, META_CLOSURE).as_object().ok_or_else(|| type_error("invalid generator closure"))?;
    let argc = saved_argc(&saved);
    let regs_slice = saved.get(GEN_META..).unwrap_or(&[]);
    let header = vm.heap.header(closure_id);
    let chunk = vm.heap.closures.get_raw(header.payload as u32).and_then(|d| d.chunk).ok_or_else(|| type_error("generator closure has no chunk"))?;
    let strict = vm.chunks.get(chunk).and_then(|e| e.as_resident()).is_some_and(|b| b.flags.has(ChunkFlags::STRICT));
    let base = vm.regs.len();
    let regs_len = chunk_max_regs(vm, chunk).max(regs_slice.len()).max(1);
    vm.regs.resize(base + regs_len, Value::UNDEFINED);
    vm.regs[base..base + regs_slice.len()].copy_from_slice(regs_slice);
    let saved_upvalues = if let Some(mut d) = vm.heap.generators.get_raw_mut(payload) {
        d.state = GeneratorState::Executing;
        saved.clear(); d.saved = saved;
        core::mem::take(&mut d.saved_upvalues)
    } else {
        Vec::new()
    };
    crate::vm::upvalue::resume_upvalues(vm, base as u32, &saved_upvalues);
    let ri = usize::from(meta.reg as u8);
    if write_reg && ri < regs_len { vm.regs[base + ri] = deliver.unwrap_or(Value::UNDEFINED); }
    crate::vm::call::pin_chunk(vm, chunk);
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new(); cold.dynamic_env = Some(gen_id); vm.cold_frames.push(cold);
    let mut flags = FRAME_IS_INVOKE | FRAME_IS_GENERATOR | FRAME_HAS_COLD;
    if strict { flags |= FRAME_IS_STRICT; }
    if guarded { flags |= FRAME_IS_GUARDED; }
    vm.frames.push(CallFrame { chunk, closure: closure_id, pc: meta.pc, reg_base: base as u32, ret_dst: 0, argc, flags, cold_idx });
    vm.active_frames = vm.active_frames.saturating_add(1);
    if let Some(error) = inject {
        let ipc = meta.pc.saturating_sub(2);
        let outcome = match error {
            StepError::Thrown(v) => crate::vm::exception::raise_throw(vm, ipc, v),
            StepError::Error(e) => crate::vm::exception::raise_error(vm, ipc, e),
        };
        if matches!(outcome, OpResult::Unhandled) {
            complete_generator(vm, payload);
            if let Some(v) = vm.pending_throw.take() { vm.pending_error = None; return Ok(Ran::Thrown(v)); }
            if let Some(e) = vm.pending_error.take() { return Err(e); }
            return Ok(Ran::Thrown(Value::UNDEFINED));
        }
    }
    match run_generator_loop(vm, host, guarded) {
        GenRun::Return(value) => {
            let state = vm.heap.generators.get_raw(payload).map(|d| d.state).unwrap_or(GeneratorState::Completed);
            if state == GeneratorState::SuspendedYield { return Ok(Ran::Suspended); }
            complete_generator(vm, payload); Ok(Ran::Returned(value))
        }
        GenRun::Throw(value) => { complete_generator(vm, payload); Ok(Ran::Thrown(value)) }
        GenRun::Error(error) => { complete_generator(vm, payload); Err(error) }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resume_generator_body(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, gen_id: ObjectId, payload: u32, saved: Vec<Value>, meta: GenMeta, deliver: Option<Value>, inject: Option<StepError>, write_reg: bool, guarded: bool) -> Result<Result<Value, Value>, JsError> {
    match run_generator_body(vm, host, gen_id, payload, saved, meta, deliver, inject, write_reg, guarded)? {
        Ran::Suspended if is_async_frame(vm, payload) => Ok(Ok(Value::UNDEFINED)),
        Ran::Suspended => {
            let data = vm.heap.generators.get_raw(payload);
            let yielded = data.map(|d| saved_get(&d.saved, META_YIELDED)).unwrap_or(Value::UNDEFINED);
            let raw = data.and_then(|d| saved_get(&d.saved, META_YIELDSTAR).as_bool()).unwrap_or(false);
            if raw { Ok(Ok(yielded)) } else { gen_result(vm, yielded, false).map(Ok) }
        }
        Ran::Returned(value) => done_result(vm, payload, value).map(Ok),
        Ran::Thrown(value) => Ok(Err(value)),
    }
}

fn pending_result(vm: &mut Vm, _payload: u32, saved: &[Value]) -> Result<Value, JsError> {
    let yielded = saved_get(saved, META_YIELDED);
    if saved_get(saved, META_YIELDSTAR).as_bool().unwrap_or(false) { return Ok(yielded); }
    gen_result(vm, yielded, false)
}
fn suspend_delegate(vm: &mut Vm, payload: u32, result: Value) -> Value {
    if let Some(mut d) = vm.heap.generators.get_raw_mut(payload) {
        d.state = GeneratorState::SuspendedYield;
        if d.saved.len() < GEN_META { d.saved.resize(GEN_META, Value::UNDEFINED); }
        d.saved[META_YIELDED] = result; d.saved[META_INITIAL] = Value::FALSE; d.saved[META_YIELDSTAR] = Value::TRUE;
    }
    result
}

fn generator_core_step(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, op: GenOp, sent: Value, guarded: bool) -> Result<Result<Value, Value>, JsError> {
    let gen_id = this.as_object().filter(|id| vm.heap.kind_of(*id) == ObjectKind::Generator).ok_or_else(|| type_error("Generator method called on incompatible receiver"))?;
    let payload = vm.heap.header(gen_id).payload as u32;
    if is_async_frame(vm, payload) { return Err(type_error("Generator method called on incompatible receiver")); }
    step_frame(vm, host, gen_id, op, sent, guarded)
}

pub(super) fn step_frame(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, gen_id: ObjectId, op: GenOp, sent: Value, guarded: bool) -> Result<Result<Value, Value>, JsError> {
    let payload = vm.heap.header(gen_id).payload as u32;
    let (state, saved) = match vm.heap.generators.get_raw(payload) {
        Some(d) => (d.state, d.saved.clone()), None => return gen_result(vm, Value::UNDEFINED, true).map(Ok),
    };
    if state == GeneratorState::Completed {
        return match op {
            GenOp::Next => done_result(vm, payload, Value::UNDEFINED).map(Ok),
            GenOp::Return => done_result(vm, payload, sent).map(Ok),
            GenOp::Throw => Ok(Err(sent)),
        };
    }
    if state == GeneratorState::Executing { return Err(type_error("Generator is already running")); }
    let mut meta = saved_meta(&saved);
    let async_gen = saved_is_async(vm, &saved);
    if async_gen && meta.phase != DelegatePhase::None {
        return delegate::resume_phase(vm, host, gen_id, payload, saved, meta, op, sent);
    }
    if saved_get(&saved, META_INITIAL).as_bool().unwrap_or(false) {
        return match op {
            GenOp::Next => { set_saved_slot(vm, payload, META_INITIAL, Value::FALSE); pending_result(vm, payload, &saved).map(Ok) }
            GenOp::Return => { complete_generator(vm, payload); gen_result(vm, sent, true).map(Ok) }
            GenOp::Throw => { complete_generator(vm, payload); Ok(Err(sent)) }
        };
    }
    let mut deliver = None; let mut inject = None; let mut returning = None;
    let mut write_reg = state == GeneratorState::SuspendedYield;
    if meta.yieldstar && meta.delegate.is_object() {
        match delegate_op(vm, host, &meta, op, sent, async_gen) {
            Ok(Delegation::Yield(r)) => return Ok(Ok(suspend_delegate(vm, payload, r))),
            Ok(Delegation::CompleteReturn(v)) => returning = Some(v),
            Ok(Delegation::ResumeBody(v)) => { deliver = Some(v); write_reg = true; }
            Ok(Delegation::Await { phase, value }) => return delegate::suspend_await(vm, payload, phase, value),
            Err(e) => { inject = Some(e); write_reg = false; }
        }
    } else {
        match op {
            GenOp::Next => { if state == GeneratorState::SuspendedYield { deliver = Some(sent); } else { write_reg = false; } }
            GenOp::Return => returning = Some(sent),
            GenOp::Throw => {
                if state == GeneratorState::SuspendedStart { complete_generator(vm, payload); return Ok(Err(sent)); }
                inject = Some(StepError::Thrown(sent)); write_reg = false;
            }
        }
    }
    if let Some(value) = returning {
        if meta.reg & YIELD_RETURN_PATH == 0 { complete_generator(vm, payload); return done_result(vm, payload, value).map(Ok); }
        meta.pc += 1; deliver = Some(value);
    }
    resume_generator_body(vm, host, gen_id, payload, saved, meta, deliver, inject, write_reg, guarded)
}

fn pack_result(vm: &mut Vm, outcome: Result<Result<Value, Value>, JsError>) -> Result<Value, JsError> {
    let (flag, value) = match outcome {
        Ok(Ok(v)) => (Value::TRUE, v), Ok(Err(v)) => (Value::FALSE, v), Err(e) => return Err(e),
    };
    let base = vm.enter_roots(); vm.root_temp(value);
    let result = array_from_values(vm, &[flag, value]);
    vm.exit_roots(base); Ok(result)
}
fn generator_native(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value], op: GenOp) -> Result<Value, JsError> {
    let this = args.first().copied().unwrap_or(Value::UNDEFINED);
    let sent = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let guarded = vm.frames.last().is_some_and(|frame| frame.has_flag(FRAME_IS_GUARDED));
    let base = vm.enter_roots(); vm.root_temp(this); vm.root_temp(sent);
    let outcome = generator_core_step(vm, host, this, op, sent, guarded);
    let packed = pack_result(vm, outcome);
    vm.exit_roots(base); packed
}
fn generator_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> { generator_native(vm, host, this, args, GenOp::Next) }
fn generator_return(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> { generator_native(vm, host, this, args, GenOp::Return) }
fn generator_throw(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> { generator_native(vm, host, this, args, GenOp::Throw) }

impl Vm {
    /// Registers the hidden generator step natives used by the prototype wrappers.
    pub(crate) fn install_generator_methods(&mut self, _host: &mut dyn HostHooks<Vm>, _proto: Value) -> Result<(), JsError> {
        let methods: [(&str, crate::vm::NativeFnPtr); 3] = [
            ("__ksGeneratorNext", generator_next), ("__ksGeneratorReturn", generator_return), ("__ksGeneratorThrow", generator_throw),
        ];
        for (name, func) in methods {
            let atom = self.atoms.intern(name);
            let native = self.register_native(atom, func);
            self.declare_global(atom, native, true);
        }
        Ok(())
    }
}
}
pub(crate) use async_fn::{call_async_fn, resume_async_fn};
pub(crate) use async_gen::{
    async_generator_next, async_generator_return, async_generator_throw, resume_async_generator,
};
pub(crate) use gen_impl::{
    create_suspended_generator, handle_await, handle_yield, is_async_fn_frame, is_async_gen_frame,
};
#[cfg(test)]
mod tests;
