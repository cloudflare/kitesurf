// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator protocol records and cached for-in enumerators.

use crate::atom::Atom;
use crate::builtins::generator::GENERATOR_PROTO_GLOBAL;
use crate::builtins::symbol::{SYMBOL_ASYNC_ITERATOR, SYMBOL_ITERATOR};
use crate::compiler::bytecode::{
    CHECK_ASYNC_ITERATOR, CHECK_ITERATOR, CHECK_STEP_RESULT, ChunkFlags, YIELD_RETURN_PATH,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::data::{
    GEN_FLAG_ASYNC, GEN_FLAG_AWAITING, GEN_FLAG_INITIAL, GEN_FLAG_YIELDSTAR, GEN_PHASE_MASK,
    GEN_PHASE_SHIFT, GenExtra,
};
use crate::heap::{ElementsKind, GeneratorData, GeneratorState, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, SymbolId, Value};

use super::{
    call_text, known_error, CallFrame, CallFrameCold, ExtOutcome, FRAME_HAS_COLD,
    FRAME_IS_GENERATOR, FRAME_IS_GUARDED, FRAME_IS_INVOKE, OpResult, RunStep, Vm, ops, property,
    property_cold,
};
use super::call::Place;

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
pub(super) mod builtin;
pub(crate) use builtin::{
    ARRAY_CONCAT_INTACT, ARRAY_SPECIES_INTACT, advance_builtin, array_concat_intact,
    array_species_intact, is_intact as arrays_are_intact, iterator_ids,
};
pub(super) use builtin::{Advanced, BuiltinIter, KnownIteration, run_builtin, step_pair};
mod create;
pub(crate) use create::remember_generators;
mod delegate;
mod for_in;
pub(crate) use for_in::{for_in_next_fast, for_in_start, for_in_start_fast};
use for_in::for_in_next;
mod protocol;
use delegate::DelegatePhase;
pub(crate) use protocol::get_iterator;
use protocol::{iterator_pair, returns_receiver};
pub(crate) use protocol::protocol_step;
mod resume;
pub(crate) use resume::{
    ParkedGen, abandon_generator, call_next, finish_generator, resume_parked_fast, spill_parked,
    step_object_iter, yield_parked_fast, yield_plain,
};
mod result;
pub(crate) use result::{iter_result_shape, make_iter_result};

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
        return Err(known_error::value_not_iterable(vm, source));
    };
    if let Some((iterator, next)) = iterator_pair(vm, host, source)? {
        return push_state(vm, host, IteratorState::Protocol { iterator, next });
    }
    let next = property::get_property(vm, host, source, Atom::NEXT)?;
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
pub use iter_gen::plain_array_items;
pub(crate) use iter_gen::{
    array_from_registers, array_from_spread, array_from_values, array_from_window,
    collect_window_values, new_array, object_with, short_template, spread_arguments, spread_value,
    template_concat_window,
};

#[rustfmt::skip] mod gen_impl {
use super::*;

const HIDDEN_ASYNC_PROTO: &str = "__ks_async_gen_proto";

/// Returns whether the top call frame is an async generator frame.
pub(crate) fn is_async_gen_frame(vm: &Vm) -> bool {
    let Some(frame) = vm.frames.last().copied() else { return false; };
    if !frame.has_flag(FRAME_IS_GENERATOR) { return false; }
    vm.chunks.get(frame.chunk).and_then(|e| e.as_resident()).is_some_and(|b| b.flags.has(ChunkFlags::ASYNC) && b.flags.has(ChunkFlags::GENERATOR))
}

#[derive(Clone, Copy)]
pub(super) struct GenBody {
    pub(super) closure: Option<ObjectId>,
    pub(super) argc: u16,
}
#[derive(Clone, Copy)]
pub(super) struct GenMeta { pub(super) pc: u32, pub(super) reg: u16, pub(super) yielded: Value, pub(super) delegate: Value, pub(super) next: Value, pub(super) yieldstar: bool, pub(super) initial: bool, pub(super) awaiting: bool, pub(super) phase: DelegatePhase }
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GenOp { Next, Return, Throw }
pub(super) enum StepError { Thrown(Value), Error(JsError) }
pub(super) enum Delegation { Yield(Value), CompleteReturn(Value), ResumeBody(Value), Await { phase: DelegatePhase, value: Value } }
pub(super) enum StepResult { Done(Value), Yield(Value), Raw(Value) }
enum GenRun { Return(Value), Throw(Value), Error(JsError) }
/// Where a resumed body stopped. What it yielded stays in the frame, because callers differ
/// in what they make of it: generators build a result object, async generators subscribe.
pub(super) enum Ran { Suspended, Returned(Value), Thrown(Value) }

fn hidden_global(vm: &mut Vm, name: &str) -> Option<Value> { let atom = vm.atoms.intern(name); vm.global_binding(atom).map(|b| b.value) }
pub(super) fn chunk_is_async(vm: &Vm, chunk: ChunkId) -> bool { vm.chunks.get(chunk).and_then(|e| e.as_resident()).is_some_and(|b| b.flags.has(ChunkFlags::ASYNC)) }
pub(super) fn chunk_max_regs(vm: &Vm, chunk: ChunkId) -> usize { vm.chunks.get(chunk).and_then(|e| e.as_resident()).map_or(1, |b| usize::from(b.max_regs).max(1)) }
pub(super) fn bool_value(value: bool) -> Value { if value { Value::TRUE } else { Value::FALSE } }
fn encode_flags(meta: GenMeta) -> u8 {
    let phase = meta.phase.code() << GEN_PHASE_SHIFT;
    let flags = (if meta.yieldstar { GEN_FLAG_YIELDSTAR } else { 0 })
        | (if meta.initial { GEN_FLAG_INITIAL } else { 0 })
        | (if meta.awaiting { GEN_FLAG_AWAITING } else { 0 });
    phase | flags
}
fn data_meta(data: &GeneratorData) -> GenMeta {
    GenMeta {
        pc: data.pc,
        reg: data.reg,
        yielded: data.yielded(),
        delegate: data.delegate(),
        next: data.next_fn(),
        yieldstar: data.flags & GEN_FLAG_YIELDSTAR != 0,
        initial: data.flags & GEN_FLAG_INITIAL != 0,
        awaiting: data.flags & GEN_FLAG_AWAITING != 0,
        phase: DelegatePhase::from_code((data.flags >> GEN_PHASE_SHIFT) & GEN_PHASE_MASK),
    }
}
/// Moves the yielded value out of a suspended frame, which must not keep it alive: a frame
/// can wait for much longer than anything else needs the value it waits for.
pub(super) fn take_yielded(vm: &mut Vm, payload: u32) -> Value {
    let Some(mut data) = vm.heap.generators.get_raw_mut_storing(payload, Value::UNDEFINED) else { return Value::UNDEFINED; };
    data.extra.as_deref_mut().map(|e| core::mem::take(&mut e.yielded)).unwrap_or_default()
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
    let cold = !meta.yielded.is_undefined() || !meta.delegate.is_undefined() || !meta.next.is_undefined();
    let extra = cold.then(|| Box::new(GenExtra { yielded: meta.yielded, delegate: meta.delegate, next: meta.next, ..GenExtra::default() }));
    let base = vm.enter_roots(); vm.root_temp(Value::from_object(closure));
    vm.root_temp(meta.yielded); vm.root_temp(meta.delegate); vm.root_temp(meta.next);
    for &value in regs { vm.root_temp(value); }
    let mut header = ObjHeader::new(ObjectKind::Generator); header.shape = ShapeId::EMPTY; header.proto = proto_override.or(vm.intrinsics.object_proto);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    let value = Value::from_object(id); vm.root_temp(value);
    let gen_raw = vm.heap.generators.alloc_raw(GeneratorData {
        state,
        flags: encode_flags(meta),
        argc,
        pc: meta.pc,
        reg: meta.reg,
        closure: Some(closure),
        saved: regs.to_vec(),
        extra,
    });
    let mut patched = vm.heap.header(id); patched.payload = u64::from(gen_raw); vm.heap.set_header(id, &patched);
    vm.exit_roots(base); Ok(value)
}

fn patch_generator_proto(vm: &mut Vm, gen_id: ObjectId, proto: Option<ObjectId>) {
    let mut header = vm.heap.header(gen_id); header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.set_header(gen_id, &header);
    if header.flags & crate::heap::FLAG_IS_PROTO != 0 { vm.heap.shapes.bump_proto_for_object(gen_id); }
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
    if let Some(generator) = create::create_plain(vm, closure, this, args, argc) { return Ok(generator); }
    let header = vm.heap.header(closure);
    let chunk = vm.heap.closures.get_raw(header.payload as u32).and_then(|d| d.chunk).ok_or_else(|| JsError::new(ErrorKind::InternalError, "closure has no chunk"))?;
    let max_regs = chunk_max_regs(vm, chunk).max(args.len() + 1);
    let async_gen = chunk_is_async(vm, chunk);
    let prologue = super::iter_gen::prologue_of(vm, chunk).ok_or_else(|| JsError::new(ErrorKind::InternalError, "generator chunk is not resident"))?;
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(closure)); vm.root_temp(this);
    for &arg in args { vm.root_temp(arg); }
    let outcome = (|| -> Result<Value, JsError> {
        if prologue.end == 0 {
            let mut regs = vec![Value::UNDEFINED; max_regs];
            regs[0] = this;
            for (index, &arg) in args.iter().enumerate() { regs[index + 1] = arg; }
            return create_generator_for_call(vm, host, closure, argc, empty_meta(0), GeneratorState::SuspendedStart, &regs);
        }
        let gen_value = create_generator(vm, closure, argc, empty_meta(prologue.end), GeneratorState::SuspendedStart, &[], None)?;
        let gen_id = gen_value.as_object().ok_or_else(|| JsError::new(ErrorKind::InternalError, "generator value is not an object"))?;
        vm.root_temp(gen_value);
        let prologue_chunk = super::iter_gen::prologue_chunk(vm, chunk, prologue)?;
        super::iter_gen::run_prologue_frame(vm, host, closure, prologue_chunk, gen_id, this, args, guarded)?;
        if async_gen {
            let proto = async_generator_proto(vm, host, closure);
            patch_generator_proto(vm, gen_id, proto);
            return Ok(async_gen::make_async(vm, gen_value));
        }
        let proto = match create::plain_proto(vm, closure) {
            Some(proto) => Some(proto),
            None => generator_object_proto(vm, host, closure)?,
        };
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
    saved.clear();
    let start = (frame.reg_base as usize).min(vm.regs.len());
    let count = chunk_max_regs(vm, frame.chunk).max(usize::from(frame.argc) + 1);
    let end = (start + count).min(vm.regs.len());
    // Closing the captured variables reads them from the registers, which are empty afterwards.
    // They are moved and not copied for the reason that `move_values` gives.
    let saved_upvalues = crate::vm::upvalue::suspend_upvalues(vm, frame.reg_base);
    saved.extend(vm.regs[start..end].iter_mut().map(core::mem::take));
    saved.resize(count, Value::UNDEFINED);
    // A closure can overwrite a captured variable while the frame waits. The cell has the
    // current value then, and a copy here would only keep the old one alive.
    for &(offset, _) in &saved_upvalues { if let Some(slot) = saved.get_mut(usize::from(offset)) { *slot = Value::UNDEFINED; } }
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::SuspendedYield;
        data.flags = (data.flags & GEN_FLAG_ASYNC) | encode_flags(meta);
        data.argc = frame.argc;
        data.pc = meta.pc;
        data.reg = meta.reg;
        data.closure = Some(frame.closure);
        data.saved = saved;
        let cold = !saved_upvalues.is_empty() || !meta.yielded.is_undefined() || !meta.delegate.is_undefined() || !meta.next.is_undefined();
        if cold {
            let extra = data.extra_mut();
            extra.yielded = meta.yielded;
            extra.delegate = meta.delegate;
            extra.next = meta.next;
            extra.saved_upvalues = saved_upvalues;
        } else if let Some(extra) = data.extra.as_deref_mut() {
            extra.yielded = Value::UNDEFINED;
            extra.delegate = Value::UNDEFINED;
            extra.next = Value::UNDEFINED;
            extra.saved_upvalues.clear();
            if extra.queue.is_none() { data.extra = None; }
        }
    }
    crate::vm::call::pop_frame_cleanup(vm, frame);
    ExtOutcome::Unhandled
}

/// Splits a failure the way a `catch` sees it: into the value of the page, or an error that
/// still has to become an object.
fn step_error(vm: &mut Vm, error: JsError) -> StepError {
    match vm.take_thrown_value(&error) { Some(thrown) => StepError::Thrown(thrown), None => StepError::Error(error) }
}
pub(super) fn user_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, key: Value) -> Result<Value, StepError> {
    let base = vm.enter_roots(); vm.root_temp(obj); vm.root_temp(key);
    let outcome = property::get_element(vm, host, obj, key).map_err(|error| step_error(vm, error));
    vm.exit_roots(base); outcome
}
fn named_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: Atom) -> Result<Value, StepError> {
    property::get_property(vm, host, obj, name).map_err(|error| step_error(vm, error))
}
pub(super) fn user_call(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callee: Value, this: Value, args: &[Value]) -> Result<Value, StepError> {
    vm.call_value(callee, this, args, host).map_err(|error| step_error(vm, error))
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
        let next = named_get(vm, host, iterator, Atom::NEXT)?;
        if !property::is_callable(vm, next) { return Err(StepError::Error(call_text::value_not_a_function(vm, next))); }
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
            if !iterator.is_object() { return Err(StepError::Error(known_error::not_an_object(vm, iterator, CHECK_ASYNC_ITERATOR))); }
            let next = iterator_next(vm, host, iterator)?;
            return Ok((iterator, next));
        }
    }
    let method = user_get(vm, host, value, Value::from_symbol(SYMBOL_ITERATOR))?;
    if method.is_undefined() || method.is_null() { return Err(StepError::Error(known_error::value_not_iterable(vm, value))); }
    if !property::is_callable(vm, method) { return Err(StepError::Error(known_error::value_not_iterable(vm, value))); }
    let iterator = if returns_receiver(vm, method, value) { value } else { user_call(vm, host, method, value, &[])? };
    if !iterator.is_object() { return Err(StepError::Error(known_error::not_an_object(vm, iterator, CHECK_ITERATOR))); }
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
        if !result.is_object() { return Err(StepError::Error(known_error::not_an_object(vm, result, CHECK_STEP_RESULT))); }
        let done = named_get(vm, host, result, Atom::DONE)?;
        if ops::to_boolean(vm, done) {
            let value = named_get(vm, host, result, Atom::VALUE)?;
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

pub(super) fn raise_step_error(vm: &mut Vm, instr_pc: u32, error: StepError) -> ExtOutcome {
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
    if vm.heap.generators.get_raw(payload).is_none() { return ExtOutcome::Unhandled; }
    let saved_upvalues = crate::vm::upvalue::suspend_upvalues(vm, frame.reg_base);
    if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        data.saved = regs;
        if !saved_upvalues.is_empty() { data.extra_mut().saved_upvalues = saved_upvalues; }
    }
    crate::vm::call::pop_frame_for_unwind(vm);
    ExtOutcome::Unhandled
}

/// Handles `yield`, `yield*` and async generator `await` suspension.
pub(crate) fn handle_yield(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, dest: usize, dest_reg: u16, delegate: bool, instr_pc: u32) -> ExtOutcome {
    let top = vm.frames.last().copied();
    if let Some(frame) = top.filter(|frame| resume::runs_in_loop(*frame)) {
        if delegate { return resume::yield_from(vm, host, frame, value, dest_reg, instr_pc); }
        return resume::yield_value(vm, frame, value, dest_reg, instr_pc);
    }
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
        if !saved_upvalues.is_empty()
            && let Some(mut data) = vm.heap.generators.get_raw_mut(payload)
        {
            data.extra_mut().saved_upvalues = saved_upvalues;
        }
    }
    vm.root_temp(gen_value);
    crate::vm::call::pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        let dest = caller.reg_base as usize + usize::from(frame.ret_dst);
        if let Some(slot) = vm.regs.get_mut(dest) { *slot = gen_value; }
    }
    vm.exit_roots(base); ExtOutcome::Caught
}

pub(super) fn complete_generator(vm: &mut Vm, payload: u32) {
    if let Some(mut d) = vm.heap.generators.get_raw_mut(payload) {
        d.state = GeneratorState::Completed;
        d.flags &= GEN_FLAG_ASYNC;
        d.closure = None;
        d.saved.clear();
        if let Some(extra) = d.extra.as_deref_mut() {
            extra.yielded = Value::UNDEFINED;
            extra.delegate = Value::UNDEFINED;
            extra.next = Value::UNDEFINED;
            extra.saved_upvalues.clear();
            if extra.queue.is_none() { d.extra = None; }
        }
    }
}
pub(super) fn gen_result(vm: &mut Vm, value: Value, done: bool) -> Result<Value, JsError> { make_iter_result(vm, value, done) }
fn is_async_frame(vm: &Vm, payload: u32) -> bool { vm.heap.generators.get_raw(payload).is_some_and(GeneratorData::is_async_queue) }
/// The result of a finished body. Async generators build the object only when the request
/// that it answers is settled.
fn done_result(vm: &mut Vm, payload: u32, value: Value) -> Result<Value, JsError> {
    if is_async_frame(vm, payload) { Ok(value) } else { gen_result(vm, value, true) }
}
fn closure_is_async(vm: &Vm, closure: Option<ObjectId>) -> bool {
    let Some(closure_id) = closure else { return false; };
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
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::NestedRun);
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
    if data.flags & GEN_FLAG_AWAITING != 0 { return Some(Suspension::Await); }
    let delegated = data.flags & GEN_FLAG_YIELDSTAR != 0;
    Some(if delegated { Suspension::Delegated } else { Suspension::Yield })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_generator_body(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, gen_id: ObjectId, payload: u32, mut saved: Vec<Value>, body: GenBody, meta: GenMeta, deliver: Option<Value>, inject: Option<StepError>, write_reg: bool, guarded: bool) -> Result<Ran, JsError> {
    let closure_id = body.closure.ok_or_else(|| type_error("invalid generator closure"))?;
    let argc = body.argc;
    let regs_slice = saved.as_mut_slice();
    let header = vm.heap.header(closure_id);
    let chunk = vm.heap.closures.get_raw(header.payload as u32).and_then(|d| d.chunk).ok_or_else(|| type_error("generator closure has no chunk"))?;
    if vm.chunks.get(chunk).and_then(|e| e.as_resident()).is_none() {
        return Err(JsError::new(ErrorKind::InternalError, "chunk is not resident"));
    }
    let base = vm.register_top();
    let regs_len = chunk_max_regs(vm, chunk).max(regs_slice.len()).max(1);
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new(); cold.dynamic_env = Some(gen_id); vm.cold_frames.push(cold);
    let mut flags = FRAME_IS_INVOKE | FRAME_IS_GENERATOR | FRAME_HAS_COLD;
    if guarded { flags |= FRAME_IS_GUARDED; }
    let place = Place { pc: meta.pc, flags, cold_idx, ..Place::new(base, usize::from(argc)) };
    crate::vm::call::push_frame(vm, chunk, closure_id, place);
    vm.claim_registers(base + regs_len);
    resume::move_back(regs_slice, &mut vm.regs[base..base + regs_len]);
    let saved_upvalues = if let Some(mut d) = vm.heap.generators.get_raw_mut(payload) {
        d.state = GeneratorState::Executing;
        saved.clear(); d.saved = saved;
        d.extra.as_deref_mut().map(|e| core::mem::take(&mut e.saved_upvalues)).unwrap_or_default()
    } else {
        Vec::new()
    };
    crate::vm::upvalue::resume_upvalues(vm, base as u32, &saved_upvalues);
    let ri = usize::from(meta.reg as u8);
    if write_reg && ri < regs_len { vm.regs[base + ri] = deliver.unwrap_or(Value::UNDEFINED); }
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
pub(super) fn resume_generator_body(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, gen_id: ObjectId, payload: u32, saved: Vec<Value>, body: GenBody, meta: GenMeta, deliver: Option<Value>, inject: Option<StepError>, write_reg: bool, guarded: bool) -> Result<Result<Value, Value>, JsError> {
    match run_generator_body(vm, host, gen_id, payload, saved, body, meta, deliver, inject, write_reg, guarded)? {
        Ran::Suspended if is_async_frame(vm, payload) => Ok(Ok(Value::UNDEFINED)),
        Ran::Suspended => {
            let (yielded, raw) = vm.heap.generators.get_raw(payload).map_or((Value::UNDEFINED, false), |d| (d.yielded(), d.flags & GEN_FLAG_YIELDSTAR != 0));
            if raw { Ok(Ok(yielded)) } else { gen_result(vm, yielded, false).map(Ok) }
        }
        Ran::Returned(value) => done_result(vm, payload, value).map(Ok),
        Ran::Thrown(value) => Ok(Err(value)),
    }
}

fn pending_result(vm: &mut Vm, meta: GenMeta) -> Result<Value, JsError> {
    if meta.yieldstar { return Ok(meta.yielded); }
    gen_result(vm, meta.yielded, false)
}
fn suspend_delegate(vm: &mut Vm, payload: u32, result: Value) -> Value {
    if let Some(mut d) = vm.heap.generators.get_raw_mut(payload) {
        d.state = GeneratorState::SuspendedYield;
        d.flags = (d.flags & !GEN_FLAG_INITIAL) | GEN_FLAG_YIELDSTAR;
        d.extra_mut().yielded = result;
    }
    result
}

fn generator_core_step(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, op: GenOp, sent: Value, guarded: bool) -> Result<Result<Value, Value>, JsError> {
    if vm.parked_gen.is_some() { resume::spill_parked(vm); }
    let gen_id = this.as_object().filter(|id| vm.heap.kind_of(*id) == ObjectKind::Generator).ok_or_else(|| type_error("Generator method called on incompatible receiver"))?;
    let payload = vm.heap.header(gen_id).payload as u32;
    if is_async_frame(vm, payload) { return Err(type_error("Generator method called on incompatible receiver")); }
    resume::open_array_delegate(vm, host, payload)?;
    step_frame(vm, host, gen_id, op, sent, guarded)
}

pub(super) fn step_frame(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, gen_id: ObjectId, op: GenOp, sent: Value, guarded: bool) -> Result<Result<Value, Value>, JsError> {
    if vm.parked_gen.is_some() { resume::spill_parked(vm); }
    let payload = vm.heap.header(gen_id).payload as u32;
    let (state, body, mut meta) = match vm.heap.generators.get_raw(payload) {
        Some(d) => (d.state, GenBody { closure: d.closure, argc: d.argc }, data_meta(d)),
        None => return gen_result(vm, Value::UNDEFINED, true).map(Ok),
    };
    if state == GeneratorState::Completed {
        return match op {
            GenOp::Next => done_result(vm, payload, Value::UNDEFINED).map(Ok),
            GenOp::Return => done_result(vm, payload, sent).map(Ok),
            GenOp::Throw => Ok(Err(sent)),
        };
    }
    if state == GeneratorState::Executing { return Err(type_error("Generator is already running")); }
    let async_gen = closure_is_async(vm, body.closure);
    if async_gen && meta.phase != DelegatePhase::None {
        let saved = vm.heap.generators.get_raw(payload).map(|d| d.saved.clone()).unwrap_or_default();
        return delegate::resume_phase(vm, host, gen_id, payload, saved, body, meta, op, sent);
    }
    if meta.initial {
        return match op {
            GenOp::Next => {
                if let Some(mut d) = vm.heap.generators.get_raw_mut_storing(payload, Value::UNDEFINED) { d.flags &= !GEN_FLAG_INITIAL; }
                pending_result(vm, meta).map(Ok)
            }
            GenOp::Return => { complete_generator(vm, payload); gen_result(vm, sent, true).map(Ok) }
            GenOp::Throw => { complete_generator(vm, payload); Ok(Err(sent)) }
        };
    }
    let mut deliver = None; let mut inject = None; let mut returning = None;
    let mut write_reg = state == GeneratorState::SuspendedYield;
    if meta.yieldstar && meta.delegate.is_object() {
        // The iterator can call this generator, which is running as far as the page can tell.
        // All ways to go on from here set another state.
        if let Some(mut d) = vm.heap.generators.get_raw_mut_same_bytes(payload) { d.state = GeneratorState::Executing; }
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
    // The steps above can run code of the page and a collection, which has to find the registers
    // in their place. From here on nothing does before the frame has them.
    let saved = vm.heap.generators.get_raw_mut(payload).map(|mut d| core::mem::take(&mut d.saved)).unwrap_or_default();
    resume_generator_body(vm, host, gen_id, payload, saved, body, meta, deliver, inject, write_reg, guarded)
}

/// Runs `next`, `return` or `throw` of a generator.
pub(crate) fn generator_method(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], op: GenOp) -> Result<Value, JsError> {
    let sent = args.first().copied().unwrap_or(Value::UNDEFINED);
    let base = vm.enter_roots(); vm.root_temp(this); vm.root_temp(sent);
    // The frame that calls this may have a guard for its own loop, which says nothing about the
    // stack that another generator needs.
    let outcome = generator_core_step(vm, host, this, op, sent, false);
    vm.exit_roots(base);
    outcome?.map_err(|thrown| crate::vm::exception::thrown_to_error(vm, host, thrown))
}
}
pub(crate) use async_fn::{await_in_async_fn, call_async_fn, is_async_fn_frame, resume_async_fn};
pub(crate) use async_gen::{
    async_generator_next, async_generator_return, async_generator_throw, resume_async_generator,
};
pub(crate) use gen_impl::{
    GenOp, create_suspended_generator, generator_method, handle_await, handle_yield,
    is_async_gen_frame,
};
#[cfg(test)]
mod tests;
