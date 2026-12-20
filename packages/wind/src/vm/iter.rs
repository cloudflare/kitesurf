// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator protocol records and cached for-in enumerators.

use crate::atom::Atom;
use crate::builtins::generator::GENERATOR_PROTO_GLOBAL;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, GeneratorData, GeneratorState, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, Value};

use super::{
    CallFrame, CallFrameCold, ExtOutcome, FRAME_HAS_COLD, FRAME_IS_GENERATOR, FRAME_IS_INVOKE,
    FRAME_IS_STRICT, OpResult, Vm, ops, property, property_cold,
};

/// One live iterator record identified by an internal integer token.
#[derive(Clone)]
pub(crate) enum IteratorState {
    Array { target: ObjectId, index: u32 },
    String { id: StringId, index: u32 },
    Keys { keys: Vec<Value>, index: u32 },
    Protocol { iterator: Value, next: Value },
    Done,
}

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

fn iterator_atom() -> Atom {
    Atom::from_symbol(SYMBOL_ITERATOR)
}

fn iterator_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<Value>, JsError> {
    let method = property::get_property(vm, host, value, iterator_atom())?;
    Ok(if property::is_callable(vm, method) {
        Some(method)
    } else {
        None
    })
}

fn iterator_pair(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<(Value, Value)>, JsError> {
    let Some(method) = iterator_method(vm, host, value)? else {
        return Ok(None);
    };
    let iterator = vm.call_value(method, value, &[], host)?;
    if !iterator.is_object() {
        return Err(type_error("iterator is not an object"));
    }
    let next_atom = vm.atoms.intern("next");
    let next = property::get_property(vm, host, iterator, next_atom)?;
    if !property::is_callable(vm, next) {
        return Err(type_error("iterator next is not a function"));
    }
    Ok(Some((iterator, next)))
}

fn protocol_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
) -> Result<(Value, bool), JsError> {
    let step = vm.call_value(next, iterator, &[], host)?;
    if !step.is_object() {
        return Err(type_error("iterator result is not an object"));
    }
    let done_atom = vm.atoms.intern("done");
    let done_value = property::get_property(vm, host, step, done_atom)?;
    if ops::to_boolean(vm, done_value) {
        return Ok((Value::UNDEFINED, true));
    }
    let value_atom = vm.atoms.intern("value");
    let value = property::get_property(vm, host, step, value_atom)?;
    Ok((value, false))
}

fn string_step(vm: &mut Vm, id: StringId, cursor: u32) -> (Value, u32) {
    let length = vm.heap.strings.len(id);
    let units = vm.heap.strings.code_units(id);
    let unit = units.get(cursor as usize).copied().unwrap_or(0);
    let low = units.get(cursor as usize + 1).copied().unwrap_or(0);
    if (0xD800..=0xDBFF).contains(&unit) && cursor + 1 < length && (0xDC00..=0xDFFF).contains(&low)
    {
        let id = vm.heap.strings.intern_utf16(&[unit, low]);
        return (Value::from_string(id), cursor + 2);
    }
    let id = if unit <= 0xFF {
        vm.heap.strings.intern_latin1(&[unit as u8])
    } else {
        vm.heap.strings.intern_utf16(&[unit])
    };
    (Value::from_string(id), cursor + 1)
}

fn push_state(vm: &mut Vm, state: IteratorState) -> Value {
    let index = vm.iterators.len() as i32;
    vm.iterators.push(Some(state));
    Value::from_i32(index)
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
        return Ok(push_state(vm, IteratorState::String { id, index: 0 }));
    }
    let Some(id) = source.as_object() else {
        return Err(type_error("value is not iterable"));
    };
    if let Some((iterator, next)) = iterator_pair(vm, host, source)? {
        return Ok(push_state(vm, IteratorState::Protocol { iterator, next }));
    }
    let next_atom = vm.atoms.intern("next");
    let next = property::get_property(vm, host, source, next_atom)?;
    if property::is_callable(vm, next) {
        return Ok(push_state(
            vm,
            IteratorState::Protocol {
                iterator: source,
                next,
            },
        ));
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array || header.elements.is_some() {
        return Ok(push_state(
            vm,
            IteratorState::Array {
                target: id,
                index: 0,
            },
        ));
    }
    let keys = property::own_enumerable_keys(vm, host, source)?;
    let _ = instr_pc;
    Ok(push_state(vm, IteratorState::Keys { keys, index: 0 }))
}

/// Starts a for-in enumerator over own and inherited enumerable keys.
pub(crate) fn for_in_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    _instr_pc: u32,
) -> Result<Value, JsError> {
    let mut keys = property::own_enumerable_keys(vm, host, source)?;
    if let Some(id) = source.as_object() {
        let mut current = vm.heap.header(id).proto;
        while let Some(proto) = current {
            let inherited = property::own_enumerable_keys(vm, host, Value::from_object(proto))?;
            keys.extend(inherited);
            current = vm.heap.header(proto).proto;
        }
    }
    Ok(push_state(vm, IteratorState::Keys { keys, index: 0 }))
}

/// Advances an iterator, returning `(value, done)`.
pub(crate) fn iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    token: Value,
) -> Result<(Value, bool), JsError> {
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
                let is_hole = vm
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
            let length = vm.heap.strings.len(id);
            if cursor >= length {
                finish_state(vm, token);
                return Ok((Value::UNDEFINED, true));
            }
            let (value, next_cursor) = string_step(vm, id, cursor);
            if let Some(IteratorState::String { index, .. }) = state_at_mut(vm, token) {
                *index = next_cursor;
            }
            Ok((value, false))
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

pub(crate) fn collect_window_values(vm: &Vm, base: usize, start: u8, count: u8) -> Vec<Value> {
    let mut values = Vec::with_capacity(usize::from(count));
    for offset in 0..usize::from(count) {
        let index = usize::from(start).saturating_add(offset);
        let value = vm
            .regs
            .get(base + index)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        values.push(value);
    }
    values
}

fn flatten_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    let header = vm.heap.header(id);
    let length = property::array_length(vm, id);
    for index in 0..length {
        let key = Value::from_i32(index as i32);
        if let Some(elements) = header.elements
            && let Some(element) = vm.heap.elements.get_elem(elements, index)
            && element.is_empty()
        {
            out.push(Value::UNDEFINED);
            continue;
        }
        out.push(property::get_element(vm, host, value, key)?);
    }
    Ok(())
}

fn flatten_string(vm: &mut Vm, id: StringId, out: &mut Vec<Value>) {
    let length = vm.heap.strings.len(id);
    let mut cursor = 0;
    while cursor < length {
        let (value, next_cursor) = string_step(vm, id, cursor);
        out.push(value);
        cursor = next_cursor;
    }
}

fn flatten_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    loop {
        let (item, done) = protocol_step(vm, host, iterator, next)?;
        if done {
            return Ok(());
        }
        out.push(item);
    }
}

pub(crate) fn flatten_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: Vec<Value>,
) -> Result<Vec<Value>, JsError> {
    let mut out = Vec::new();
    for value in values {
        if let Some(id) = value.as_string() {
            flatten_string(vm, id, &mut out);
            continue;
        }
        if let Some(id) = value.as_object() {
            if vm.heap.header(id).kind == ObjectKind::Array {
                flatten_array(vm, host, value, id, &mut out)?;
                continue;
            }
            if let Some((iterator, next)) = iterator_pair(vm, host, value)? {
                flatten_iterator(vm, host, iterator, next, &mut out)?;
                continue;
            }
        }
        out.push(value);
    }
    Ok(out)
}

pub(crate) fn spread_arguments(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Vec<Value>, JsError> {
    let values = collect_window_values(vm, base, start, count);
    flatten_values(vm, host, values)
}

pub(crate) fn array_from_values(vm: &mut Vm, values: &[Value]) -> Value {
    let mut kind = ElementsKind::Empty;
    for (index, &value) in values.iter().enumerate() {
        kind.set(index as u32, value);
    }
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = vm.intrinsics.array_proto;
    let base_roots = vm.enter_roots();
    let object = vm.heap.alloc_object(SlabClass::Class0, header);
    vm.root_temp(Value::from_object(object));
    let elements = if values.is_empty() {
        vm.heap.alloc_elements(ElementsKind::Empty)
    } else {
        vm.heap.alloc_elements(kind)
    };
    let mut patched = vm.heap.header(object);
    patched.elements = Some(elements);
    vm.heap.set_header(object, &patched);
    vm.exit_roots(base_roots);
    Value::from_object(object)
}

pub(crate) fn template_concat_values(vm: &mut Vm, values: Vec<Value>) -> Result<Value, JsError> {
    let mut result: Option<StringId> = None;
    for value in values {
        let text = ops::to_string_value(vm, value)?;
        let Some(id) = text.as_string() else {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "string conversion failed",
            ));
        };
        result = Some(match result {
            Some(left) => vm.heap.strings.rope(left, id),
            None => id,
        });
    }
    let value = result.map_or(Value::from_string(StringId::EMPTY), Value::from_string);
    Ok(value)
}

const GEN_META: usize = 9;
const META_CLOSURE: usize = 0;
const META_ARGC: usize = 1;
const META_PC: usize = 2;
const META_REG: usize = 3;
const META_YIELDED: usize = 4;
const META_DELEGATE: usize = 5;
const META_DPOS: usize = 6;
const META_YIELDSTAR: usize = 7;
const META_INITIAL: usize = 8;

#[derive(Clone, Copy)]
struct GenMeta {
    pc: u32,
    reg: u8,
    yielded: Value,
    delegate: Option<Value>,
    yieldstar: bool,
    initial: bool,
}

fn chunk_max_regs(vm: &Vm, chunk: ChunkId) -> usize {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .map_or(1, |body| usize::from(body.max_regs).max(1))
}

fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn encode_saved(closure: ObjectId, argc: u16, meta: GenMeta, regs: &[Value]) -> Vec<Value> {
    let mut saved = Vec::with_capacity(GEN_META + regs.len());
    saved.push(Value::from_object(closure));
    saved.push(Value::from_i32(i32::from(argc)));
    saved.push(Value::from_i32(meta.pc as i32));
    saved.push(Value::from_i32(i32::from(meta.reg)));
    saved.push(meta.yielded);
    saved.push(meta.delegate.unwrap_or(Value::UNDEFINED));
    saved.push(Value::from_i32(0));
    saved.push(bool_value(meta.yieldstar));
    saved.push(bool_value(meta.initial));
    saved.extend_from_slice(regs);
    saved
}

fn saved_get(saved: &[Value], index: usize) -> Value {
    saved.get(index).copied().unwrap_or(Value::UNDEFINED)
}

fn saved_argc(saved: &[Value]) -> u16 {
    saved_get(saved, META_ARGC)
        .as_i32()
        .unwrap_or(0)
        .clamp(0, 65535) as u16
}

fn saved_meta(saved: &[Value]) -> GenMeta {
    let delegate = saved_get(saved, META_DELEGATE);
    GenMeta {
        pc: saved_get(saved, META_PC).as_i32().unwrap_or(0).max(0) as u32,
        reg: saved_get(saved, META_REG)
            .as_i32()
            .unwrap_or(0)
            .clamp(0, i32::from(u8::MAX)) as u8,
        yielded: saved_get(saved, META_YIELDED),
        delegate: (!delegate.is_undefined()).then_some(delegate),
        yieldstar: saved_get(saved, META_YIELDSTAR).as_bool().unwrap_or(false),
        initial: saved_get(saved, META_INITIAL).as_bool().unwrap_or(false),
    }
}

fn set_saved_slot(vm: &mut Vm, payload: u32, index: usize, value: Value) {
    if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
        if data.saved.len() < GEN_META {
            data.saved.resize(GEN_META, Value::UNDEFINED);
        }
        data.saved[index] = value;
    }
}

fn is_default_function_proto(vm: &mut Vm, closure: ObjectId, proto_id: ObjectId) -> bool {
    let header = vm.heap.header(proto_id);
    if header.shape == ShapeId::DICT || header.proto != vm.intrinsics.object_proto {
        return false;
    }
    let atom = vm.atoms.intern("constructor");
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return false;
    };
    if slot.flags.is_accessor() {
        return false;
    }
    property::read_own_slot(vm, proto_id, header, slot.offset).as_object() == Some(closure)
}

fn generator_object_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
) -> Result<Option<ObjectId>, JsError> {
    let shared = {
        let atom = vm.atoms.intern(GENERATOR_PROTO_GLOBAL);
        vm.global_binding(atom)
            .and_then(|binding| binding.value.as_object())
    };
    let proto_atom = vm.atom_prototype;
    let value = property::get_property(vm, host, Value::from_object(closure), proto_atom)?;
    let Some(proto_id) = value.as_object() else {
        return Ok(shared);
    };
    if let Some(shared_id) = shared
        && proto_id != shared_id
        && is_default_function_proto(vm, closure, proto_id)
    {
        let mut header = vm.heap.header(proto_id);
        header.proto = Some(shared_id);
        vm.heap.set_header(proto_id, &header);
        vm.heap.shapes.bump_proto_for_object(proto_id);
    }
    Ok(Some(proto_id))
}

fn create_generator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    argc: u16,
    meta: GenMeta,
    state: GeneratorState,
    regs: &[Value],
) -> Result<Value, JsError> {
    let proto = generator_object_proto(vm, host, closure)?.or(vm.intrinsics.object_proto);
    let saved = encode_saved(closure, argc, meta, regs);
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(closure));
    for &value in &saved {
        vm.root_temp(value);
    }
    let mut header = ObjHeader::new(ObjectKind::Generator);
    header.shape = ShapeId::EMPTY;
    header.proto = proto;
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    let value = Value::from_object(id);
    vm.root_temp(value);
    let gen_raw = vm.heap.generators.alloc_raw(GeneratorData { state, saved });
    let mut patched = vm.heap.header(id);
    patched.payload = u64::from(gen_raw);
    vm.heap.set_header(id, &patched);
    vm.exit_roots(base);
    Ok(value)
}

/// Creates a suspended-start generator object without running its body.
pub(crate) fn create_suspended_generator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    this: Value,
    args: &[Value],
    argc: u16,
) -> Result<Value, JsError> {
    let header = vm.heap.header(closure);
    let chunk = vm
        .heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "closure has no chunk"))?;
    let max_regs = chunk_max_regs(vm, chunk).max(args.len() + 1);
    let mut regs = vec![Value::UNDEFINED; max_regs];
    regs[0] = this;
    for (index, &arg) in args.iter().enumerate() {
        regs[index + 1] = arg;
    }
    let meta = GenMeta {
        pc: 0,
        reg: 0,
        yielded: Value::UNDEFINED,
        delegate: None,
        yieldstar: false,
        initial: false,
    };
    create_generator(
        vm,
        host,
        closure,
        argc,
        meta,
        GeneratorState::SuspendedStart,
        &regs,
    )
}

fn generate_saved_regs(vm: &Vm, frame: CallFrame) -> Vec<Value> {
    let count = chunk_max_regs(vm, frame.chunk).max(usize::from(frame.argc) + 1);
    let mut saved = vec![Value::UNDEFINED; count];
    let base = frame.reg_base as usize;
    for (offset, slot) in saved.iter_mut().enumerate() {
        let value = vm.regs.get(base + offset).copied();
        *slot = value.unwrap_or(Value::UNDEFINED);
    }
    saved
}

fn suspend_generator(vm: &mut Vm, frame: CallFrame, gen_id: ObjectId, meta: GenMeta) -> ExtOutcome {
    let regs = generate_saved_regs(vm, frame);
    let saved = encode_saved(frame.closure, frame.argc, meta, &regs);
    let payload = vm.heap.header(gen_id).payload as u32;
    if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::SuspendedYield;
        data.saved = saved;
    }
    super::call::pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        let top = super::call::caller_top(vm, caller);
        super::call::restore_regs(vm, top);
    }
    ExtOutcome::Unhandled
}

/// Handles `yield` and `yield*` inside a generator frame.
pub(crate) fn handle_yield(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    dest: usize,
    dest_reg: u8,
    delegate: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    let yielded;
    let mut delegate_value = None;
    let mut yieldstar = false;
    if delegate {
        let base = vm.enter_roots();
        vm.root_temp(value);
        let mut values = Vec::new();
        let collected =
            crate::builtins::collections::for_each_iterable(vm, host, value, |vm, _, item| {
                vm.root_temp(item);
                values.push(item);
                Ok(())
            });
        vm.exit_roots(base);
        if let Err(error) = collected {
            return match super::exception::raise_error(vm, instr_pc, error) {
                OpResult::Caught => ExtOutcome::Caught,
                _ => ExtOutcome::Unhandled,
            };
        }
        if values.is_empty() {
            if let Some(slot) = vm.regs.get_mut(dest) {
                *slot = Value::UNDEFINED;
            }
            return ExtOutcome::Continue;
        }
        let mut iter = values.into_iter();
        yielded = iter.next().unwrap_or(Value::UNDEFINED);
        let rest: Vec<Value> = iter.collect();
        if !rest.is_empty() {
            for &item in &rest {
                vm.root_temp(item);
            }
            delegate_value = Some(array_from_values(vm, &rest));
            yieldstar = true;
        }
    } else {
        yielded = value;
    }
    vm.root_temp(yielded);
    if let Some(delegate) = delegate_value {
        vm.root_temp(delegate);
    }
    let meta = GenMeta {
        pc: instr_pc + 2,
        reg: dest_reg,
        yielded,
        delegate: delegate_value,
        yieldstar,
        initial: false,
    };
    let resumed = frame.has_flag(FRAME_IS_INVOKE) && frame.has_flag(FRAME_IS_GENERATOR);
    if resumed {
        let gen_id = if frame.has_cold() {
            vm.cold_frames
                .get(frame.cold_idx as usize)
                .and_then(|cold| cold.dynamic_env)
        } else {
            None
        };
        let Some(gen_id) = gen_id else {
            return ExtOutcome::Unhandled;
        };
        return suspend_generator(vm, frame, gen_id, meta);
    }
    let regs = generate_saved_regs(vm, frame);
    let initial = GenMeta {
        initial: true,
        ..meta
    };
    let gen_value = match create_generator(
        vm,
        host,
        frame.closure,
        frame.argc,
        initial,
        GeneratorState::SuspendedYield,
        &regs,
    ) {
        Ok(value) => value,
        Err(error) => {
            return match super::exception::raise_error(vm, instr_pc, error) {
                OpResult::Caught => ExtOutcome::Caught,
                _ => ExtOutcome::Unhandled,
            };
        }
    };
    vm.root_temp(gen_value);
    super::call::pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        let top = super::call::caller_top(vm, caller);
        super::call::restore_regs(vm, top);
        let dest = caller.reg_base as usize + usize::from(frame.ret_dst);
        if let Some(slot) = vm.regs.get_mut(dest) {
            *slot = gen_value;
        }
    }
    ExtOutcome::Caught
}

fn generator_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let gen_id = this
        .as_object()
        .filter(|id| vm.heap.kind_of(*id) == ObjectKind::Generator)
        .ok_or_else(|| type_error("Generator method called on incompatible receiver"))?;
    let sent = args.first().copied().unwrap_or(Value::UNDEFINED);
    let base = vm.enter_roots();
    vm.root_temp(this);
    vm.root_temp(sent);
    let result = generator_next_inner(vm, host, gen_id, sent);
    vm.exit_roots(base);
    result
}

fn generator_next_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gen_id: ObjectId,
    sent: Value,
) -> Result<Value, JsError> {
    let payload = vm.heap.header(gen_id).payload as u32;
    let (state, saved) = match vm.heap.generators.get_raw(payload) {
        Some(data) => (data.state, data.saved.clone()),
        None => return property_cold::make_iter_result(vm, Value::UNDEFINED, true),
    };
    if state == GeneratorState::Completed {
        return property_cold::make_iter_result(vm, Value::UNDEFINED, true);
    }
    if saved_get(&saved, META_INITIAL).as_bool().unwrap_or(false) {
        set_saved_slot(vm, payload, META_INITIAL, Value::FALSE);
        let yielded = saved_get(&saved, META_YIELDED);
        return property_cold::make_iter_result(vm, yielded, false);
    }
    let delegate = saved_get(&saved, META_DELEGATE);
    if let Some(array_id) = delegate.as_object() {
        let pos = saved_get(&saved, META_DPOS).as_i32().unwrap_or(0).max(0) as u32;
        let len = property::array_length(vm, array_id);
        if pos < len {
            let value = property::get_element(vm, host, delegate, Value::from_i32(pos as i32))?;
            if pos + 1 >= len {
                set_saved_slot(vm, payload, META_DELEGATE, Value::UNDEFINED);
            } else {
                set_saved_slot(vm, payload, META_DPOS, Value::from_i32((pos + 1) as i32));
            }
            return property_cold::make_iter_result(vm, value, false);
        }
        set_saved_slot(vm, payload, META_DELEGATE, Value::UNDEFINED);
    }
    if state == GeneratorState::Executing {
        return Err(type_error("Generator is already running"));
    }
    let meta = saved_meta(&saved);
    let closure_id = saved_get(&saved, META_CLOSURE)
        .as_object()
        .ok_or_else(|| type_error("invalid generator closure"))?;
    let argc = saved_argc(&saved);
    let saved = saved.get(GEN_META..).unwrap_or(&[]);
    let closure_header = vm.heap.header(closure_id);
    let chunk = vm
        .heap
        .closures
        .get_raw(closure_header.payload as u32)
        .and_then(|data| data.chunk)
        .ok_or_else(|| type_error("generator closure has no chunk"))?;
    let strict = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some_and(|body| {
            body.flags
                .has(crate::compiler::bytecode::ChunkFlags::STRICT)
        });
    let base = vm.regs.len();
    let regs_len = chunk_max_regs(vm, chunk).max(saved.len()).max(1);
    vm.regs.resize(base + regs_len, Value::UNDEFINED);
    vm.regs[base..base + saved.len()].copy_from_slice(saved);
    let reg_index = usize::from(meta.reg);
    if state == GeneratorState::SuspendedYield && reg_index < regs_len {
        vm.regs[base + reg_index] = if meta.yieldstar {
            Value::UNDEFINED
        } else {
            sent
        };
    }
    super::call::pin_chunk(vm, chunk);
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new();
    cold.dynamic_env = Some(gen_id);
    vm.cold_frames.push(cold);
    let mut flags = FRAME_IS_INVOKE | FRAME_IS_GENERATOR | FRAME_HAS_COLD;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    vm.frames.push(CallFrame {
        chunk,
        closure: closure_id,
        pc: meta.pc,
        reg_base: base as u32,
        ret_dst: 0,
        argc,
        flags,
        cold_idx,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::Executing;
        data.saved.clear();
    }
    match vm.run_to_completion(host) {
        Ok(value) => generator_finish_result(vm, payload, value),
        Err(error) => {
            if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
                data.state = GeneratorState::Completed;
                data.saved.clear();
            }
            Err(error)
        }
    }
}

fn generator_finish_result(vm: &mut Vm, payload: u32, value: Value) -> Result<Value, JsError> {
    let state = vm
        .heap
        .generators
        .get_raw(payload)
        .map(|data| data.state)
        .unwrap_or(GeneratorState::Completed);
    if state == GeneratorState::SuspendedYield {
        let yielded = vm
            .heap
            .generators
            .get_raw(payload)
            .map(|data| saved_get(&data.saved, META_YIELDED))
            .unwrap_or(Value::UNDEFINED);
        return property_cold::make_iter_result(vm, yielded, false);
    }
    if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::Completed;
        data.saved.clear();
    }
    property_cold::make_iter_result(vm, value, true)
}

fn generator_return(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let gen_id = this
        .as_object()
        .filter(|id| vm.heap.kind_of(*id) == ObjectKind::Generator)
        .ok_or_else(|| type_error("Generator method called on incompatible receiver"))?;
    let payload = vm.heap.header(gen_id).payload as u32;
    if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::Completed;
        data.saved.clear();
    }
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    property_cold::make_iter_result(vm, value, true)
}

fn generator_throw(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let gen_id = this
        .as_object()
        .filter(|id| vm.heap.kind_of(*id) == ObjectKind::Generator)
        .ok_or_else(|| type_error("Generator method called on incompatible receiver"))?;
    let payload = vm.heap.header(gen_id).payload as u32;
    if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::Completed;
        data.saved.clear();
    }
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    Err(super::exception::thrown_to_error(vm, value))
}

impl Vm {
    /// Installs the generator methods onto `%GeneratorPrototype%`.
    pub(crate) fn install_generator_methods(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        proto: Value,
    ) -> Result<(), JsError> {
        let Some(proto_id) = proto.as_object() else {
            return Ok(());
        };
        let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
        let methods: [(&str, super::NativeFnPtr); 3] = [
            ("next", generator_next),
            ("return", generator_return),
            ("throw", generator_throw),
        ];
        for (name, func) in methods {
            let atom = self.atoms.intern(name);
            let native = self.register_native(atom, func);
            super::property::define_data_property(self, host, proto_id, atom, native, flags)?;
        }
        Ok(())
    }
}
