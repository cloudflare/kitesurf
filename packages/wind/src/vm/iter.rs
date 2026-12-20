// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator protocol records and cached for-in enumerators.

use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, GeneratorData, GeneratorState, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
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

const GEN_PC: &str = "__ksGenPc";
const GEN_REG: &str = "__ksGenReg";
const GEN_YIELDED: &str = "__ksGenYielded";
const GEN_DELEGATE: &str = "__ksGenDelegate";
const GEN_DPOS: &str = "__ksGenDPos";
const GEN_YIELDSTAR: &str = "__ksGenYieldStar";
const GEN_INITIAL: &str = "__ksGenInitial";
const GEN_CLOSURE: &str = "__ksGenClosure";
const GEN_ARGC: &str = "__ksGenArgc";

fn gen_get(vm: &mut Vm, id: ObjectId, key: &str) -> Option<Value> {
    let header = vm.heap.header(id);
    if header.shape != ShapeId::DICT {
        return None;
    }
    let atom = vm.atoms.intern(key);
    vm.heap
        .dicts
        .get_raw(header.aux)
        .and_then(|dict| dict.get(atom))
        .map(|entry| entry.value)
}

fn gen_set(vm: &mut Vm, id: ObjectId, key: &str, value: Value) {
    let header = vm.heap.header(id);
    if header.shape != ShapeId::DICT {
        return;
    }
    let atom = vm.atoms.intern(key);
    if let Some(dict) = vm.heap.dicts.get_raw_mut(header.aux) {
        dict.insert(atom, PropertyFlags::NONE, value, Value::UNDEFINED);
    }
}

fn gen_native(vm: &mut Vm, name: &str, func: super::NativeFnPtr) -> Value {
    let atom = vm.atoms.intern(name);
    if let Some(binding) = vm.global_binding(atom) {
        return binding.value;
    }
    let value = vm.register_native(atom, func);
    vm.declare_global(atom, value, true);
    value
}

#[derive(Clone, Copy)]
struct GenMeta {
    pc: u32,
    reg: u8,
    yielded: Value,
    delegate: Option<Value>,
    yieldstar: bool,
}

fn chunk_max_regs(vm: &Vm, chunk: ChunkId) -> usize {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .map_or(1, |body| usize::from(body.max_regs).max(1))
}

fn create_generator(
    vm: &mut Vm,
    frame: CallFrame,
    meta: GenMeta,
    pending_initial: bool,
    saved: Vec<Value>,
) -> Value {
    let next_fn = gen_native(vm, "__ksGenNext", generator_next);
    let return_fn = gen_native(vm, "__ksGenReturn", generator_return);
    let throw_fn = gen_native(vm, "__ksGenThrow", generator_throw);
    let self_fn = gen_native(vm, "__ksGenSelf", generator_self);
    let next_atom = vm.atoms.intern("next");
    let return_atom = vm.atoms.intern("return");
    let throw_atom = vm.atoms.intern("throw");
    let iter_atom = iterator_atom();
    let pc_atom = vm.atoms.intern(GEN_PC);
    let reg_atom = vm.atoms.intern(GEN_REG);
    let yielded_atom = vm.atoms.intern(GEN_YIELDED);
    let delegate_atom = vm.atoms.intern(GEN_DELEGATE);
    let dpos_atom = vm.atoms.intern(GEN_DPOS);
    let yieldstar_atom = vm.atoms.intern(GEN_YIELDSTAR);
    let initial_atom = vm.atoms.intern(GEN_INITIAL);
    let closure_atom = vm.atoms.intern(GEN_CLOSURE);
    let argc_atom = vm.atoms.intern(GEN_ARGC);
    let mut header = ObjHeader::new(ObjectKind::Generator);
    header.shape = ShapeId::EMPTY;
    header.proto = vm.intrinsics.object_proto;
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    let value = Value::from_object(id);
    vm.root_temp(value);
    let mut dict = DictObject::new();
    let method_flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    dict.insert(next_atom, method_flags, next_fn, Value::UNDEFINED);
    dict.insert(return_atom, method_flags, return_fn, Value::UNDEFINED);
    dict.insert(throw_atom, method_flags, throw_fn, Value::UNDEFINED);
    dict.insert(iter_atom, method_flags, self_fn, Value::UNDEFINED);
    dict.insert(
        pc_atom,
        PropertyFlags::NONE,
        Value::from_i32(meta.pc as i32),
        Value::UNDEFINED,
    );
    dict.insert(
        reg_atom,
        PropertyFlags::NONE,
        Value::from_i32(i32::from(meta.reg)),
        Value::UNDEFINED,
    );
    dict.insert(
        yielded_atom,
        PropertyFlags::NONE,
        meta.yielded,
        Value::UNDEFINED,
    );
    dict.insert(
        delegate_atom,
        PropertyFlags::NONE,
        meta.delegate.unwrap_or(Value::UNDEFINED),
        Value::UNDEFINED,
    );
    dict.insert(
        dpos_atom,
        PropertyFlags::NONE,
        Value::from_i32(0),
        Value::UNDEFINED,
    );
    let star = if meta.yieldstar {
        Value::TRUE
    } else {
        Value::FALSE
    };
    dict.insert(yieldstar_atom, PropertyFlags::NONE, star, Value::UNDEFINED);
    let init = if pending_initial {
        Value::TRUE
    } else {
        Value::FALSE
    };
    dict.insert(initial_atom, PropertyFlags::NONE, init, Value::UNDEFINED);
    dict.insert(
        closure_atom,
        PropertyFlags::NONE,
        Value::from_object(frame.closure),
        Value::UNDEFINED,
    );
    dict.insert(
        argc_atom,
        PropertyFlags::NONE,
        Value::from_i32(i32::from(frame.argc)),
        Value::UNDEFINED,
    );
    let dict_id = vm.heap.alloc_dict(dict);
    let gen_raw = vm.heap.generators.alloc_raw(GeneratorData {
        state: GeneratorState::SuspendedYield,
        saved,
    });
    let mut patched = vm.heap.header(id);
    patched.shape = ShapeId::DICT;
    patched.aux = dict_id.raw();
    patched.payload = u64::from(gen_raw);
    vm.heap.set_header(id, &patched);
    value
}

fn generate_saved_regs(vm: &Vm, frame: CallFrame) -> Vec<Value> {
    let max_regs = chunk_max_regs(vm, frame.chunk);
    let base = frame.reg_base as usize;
    let mut saved = Vec::with_capacity(max_regs);
    for offset in 0..max_regs {
        saved.push(
            vm.regs
                .get(base + offset)
                .copied()
                .unwrap_or(Value::UNDEFINED),
        );
    }
    saved
}

fn suspend_generator(vm: &mut Vm, frame: CallFrame, gen_id: ObjectId, meta: GenMeta) -> ExtOutcome {
    let saved = generate_saved_regs(vm, frame);
    let payload = vm.heap.header(gen_id).payload as u32;
    if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::SuspendedYield;
        data.saved = saved;
    }
    gen_set(vm, gen_id, GEN_PC, Value::from_i32(meta.pc as i32));
    gen_set(vm, gen_id, GEN_REG, Value::from_i32(i32::from(meta.reg)));
    gen_set(vm, gen_id, GEN_YIELDED, meta.yielded);
    gen_set(
        vm,
        gen_id,
        GEN_DELEGATE,
        meta.delegate.unwrap_or(Value::UNDEFINED),
    );
    gen_set(vm, gen_id, GEN_DPOS, Value::from_i32(0));
    let star = if meta.yieldstar {
        Value::TRUE
    } else {
        Value::FALSE
    };
    gen_set(vm, gen_id, GEN_YIELDSTAR, star);
    gen_set(vm, gen_id, GEN_INITIAL, Value::FALSE);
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
    let saved = generate_saved_regs(vm, frame);
    let gen_value = create_generator(vm, frame, meta, true, saved);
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
    let state = vm
        .heap
        .generators
        .get_raw(payload)
        .map(|data| data.state)
        .unwrap_or(GeneratorState::Completed);
    if state == GeneratorState::Completed {
        return property_cold::make_iter_result(vm, Value::UNDEFINED, true);
    }
    if gen_get(vm, gen_id, GEN_INITIAL)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        gen_set(vm, gen_id, GEN_INITIAL, Value::FALSE);
        let yielded = gen_get(vm, gen_id, GEN_YIELDED).unwrap_or(Value::UNDEFINED);
        return property_cold::make_iter_result(vm, yielded, false);
    }
    if let Some(delegate) = gen_get(vm, gen_id, GEN_DELEGATE)
        && let Some(array_id) = delegate.as_object()
    {
        let pos = gen_get(vm, gen_id, GEN_DPOS)
            .and_then(|value| value.as_i32())
            .unwrap_or(0)
            .max(0) as u32;
        let len = property::array_length(vm, array_id);
        if pos < len {
            let value = property::get_element(vm, host, delegate, Value::from_i32(pos as i32))?;
            if pos + 1 >= len {
                gen_set(vm, gen_id, GEN_DELEGATE, Value::UNDEFINED);
            } else {
                gen_set(vm, gen_id, GEN_DPOS, Value::from_i32((pos + 1) as i32));
            }
            return property_cold::make_iter_result(vm, value, false);
        }
        gen_set(vm, gen_id, GEN_DELEGATE, Value::UNDEFINED);
    }
    if state == GeneratorState::Executing {
        return Err(type_error("Generator is already running"));
    }
    let saved = vm
        .heap
        .generators
        .get_raw(payload)
        .map(|data| data.saved.clone())
        .unwrap_or_default();
    if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::Executing;
        data.saved.clear();
    }
    let pc = gen_get(vm, gen_id, GEN_PC)
        .and_then(|value| value.as_i32())
        .unwrap_or(0) as u32;
    let reg = gen_get(vm, gen_id, GEN_REG)
        .and_then(|value| value.as_i32())
        .unwrap_or(0) as u8;
    let closure_id = gen_get(vm, gen_id, GEN_CLOSURE)
        .and_then(|value| value.as_object())
        .ok_or_else(|| type_error("invalid generator closure"))?;
    let argc = gen_get(vm, gen_id, GEN_ARGC)
        .and_then(|value| value.as_i32())
        .unwrap_or(0)
        .max(0) as u16;
    let yieldstar = gen_get(vm, gen_id, GEN_YIELDSTAR)
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if yieldstar {
        gen_set(vm, gen_id, GEN_YIELDSTAR, Value::FALSE);
    }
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
    let max_regs = chunk_max_regs(vm, chunk);
    let base = vm.regs.len();
    let regs_len = max_regs.max(saved.len());
    vm.regs.resize(base + regs_len, Value::UNDEFINED);
    vm.regs[base..base + saved.len()].copy_from_slice(&saved);
    let reg_index = usize::from(reg);
    if reg_index < regs_len {
        vm.regs[base + reg_index] = if yieldstar { Value::UNDEFINED } else { sent };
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
        pc,
        reg_base: base as u32,
        ret_dst: 0,
        argc,
        flags,
        cold_idx,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    match vm.run_to_completion(host) {
        Ok(value) => {
            let state = vm
                .heap
                .generators
                .get_raw(payload)
                .map(|data| data.state)
                .unwrap_or(GeneratorState::Completed);
            if state == GeneratorState::SuspendedYield {
                let yielded = gen_get(vm, gen_id, GEN_YIELDED).unwrap_or(Value::UNDEFINED);
                property_cold::make_iter_result(vm, yielded, false)
            } else {
                if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
                    data.state = GeneratorState::Completed;
                    data.saved.clear();
                }
                property_cold::make_iter_result(vm, value, true)
            }
        }
        Err(error) => {
            if let Some(data) = vm.heap.generators.get_raw_mut(payload) {
                data.state = GeneratorState::Completed;
                data.saved.clear();
            }
            Err(error)
        }
    }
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

fn generator_self(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(this)
}
