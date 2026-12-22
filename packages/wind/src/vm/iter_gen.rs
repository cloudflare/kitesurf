// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generator parameter-prologue execution, spread flattening, and array builders.

use super::*;
use crate::builtins::array_ops::kind_from_values;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::error::{ErrorKind, JsError};
use crate::compiler::bytecode::{
    ChunkBody, ChunkFlags, ExtOp, Opcode, PrimKind, decode_a, decode_bx, decode_c, decode_op,
    decode_sbx, decode_sjx, encode_abx,
};
use crate::error::Span;
use crate::shape::PropertyFlags;

pub(super) const PROLOGUE_CHUNK_FLAG: u16 = 1 << 15;
const PROLOGUE_CACHE_GLOBAL: &str = "__ksGeneratorPrologueCache";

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

fn push_rooted(vm: &mut Vm, out: &mut Vec<Value>, value: Value) {
    vm.root_temp(value);
    out.push(value);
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
            push_rooted(vm, out, Value::UNDEFINED);
            continue;
        }
        let item = property::get_element(vm, host, value, key)?;
        push_rooted(vm, out, item);
    }
    Ok(())
}

fn flatten_string(vm: &mut Vm, id: StringId, out: &mut Vec<Value>) {
    let mut cursor = 0;
    while let Some((piece, next_cursor)) = vm.heap.strings.next_code_point(id, cursor) {
        push_rooted(vm, out, Value::from_string(piece));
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
        push_rooted(vm, out, item);
    }
}

fn own_data_value(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let (flags, value, _) = property::own_private(vm, id, atom)?;
    if flags.is_accessor() {
        return None;
    }
    Some(value)
}

fn is_array_values_native(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| vm.atoms.resolve(native.name) == Some("values"))
}

fn has_default_array_iterator(vm: &mut Vm, id: ObjectId) -> bool {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return false;
    };
    if vm.heap.header(id).proto != Some(array_proto) {
        return false;
    }
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    if property::own_private(vm, id, iter_atom).is_some() {
        return false;
    }
    let Some(iter_value) = own_data_value(vm, array_proto, iter_atom) else {
        return false;
    };
    let values_atom = vm.atoms.intern("values");
    let Some(values_value) = own_data_value(vm, array_proto, values_atom) else {
        return false;
    };
    if iter_value.to_bits() != values_value.to_bits() {
        return false;
    }
    is_array_values_native(vm, iter_value)
}

pub(crate) fn flatten_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: Vec<Value>,
) -> Result<Vec<Value>, JsError> {
    let base = vm.enter_roots();
    for &value in &values {
        vm.root_temp(value);
    }
    let outcome = flatten_values_inner(vm, host, values);
    vm.exit_roots(base);
    outcome
}

fn flatten_values_inner(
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
            if vm.heap.header(id).kind == ObjectKind::Array && has_default_array_iterator(vm, id) {
                flatten_array(vm, host, value, id, &mut out)?;
                continue;
            }
            let (iterator, next) = get_iterator(vm, host, value)?;
            flatten_iterator(vm, host, iterator, next, &mut out)?;
            continue;
        }
        return Err(JsError::new(ErrorKind::TypeError, "value is not iterable"));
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

/// Creates an object with `properties` on a shape that all objects made this way share. The
/// caller keeps the values alive and picks a `class` with a slot for each of them.
pub(crate) fn object_with<const N: usize>(
    vm: &mut Vm,
    class: SlabClass,
    mut header: ObjHeader,
    flags: PropertyFlags,
    properties: [(Atom, Value); N],
) -> ObjectId {
    header.shape = ShapeId::EMPTY;
    for (atom, _) in properties {
        header.shape = vm.heap.shapes.transition(header.shape, atom, flags);
    }
    let id = vm.rooted_alloc_object(class, header);
    for (slot, (_, value)) in (0..).zip(properties) {
        vm.heap.set_inline_value(id, slot, value);
    }
    id
}
pub(crate) fn array_from_values(vm: &mut Vm, values: &[Value]) -> Value {
    let base_roots = vm.enter_roots();
    for &value in values {
        vm.root_temp(value);
    }
    let array = new_array(vm, kind_from_values(values));
    vm.exit_roots(base_roots);
    array
}

/// Reads the values where the literal computed them. They stay in their registers until the
/// array holds them, so they need neither a copy nor roots of their own.
pub(crate) fn array_from_window(vm: &mut Vm, base: usize, start: u8, count: u8) -> Value {
    let start = base + usize::from(start);
    match vm.regs.get(start..start + usize::from(count)) {
        Some(values) => {
            let kind = kind_from_values(values);
            new_array(vm, kind)
        }
        None => array_from_values(vm, &[]),
    }
}

fn new_array(vm: &mut Vm, kind: ElementsKind) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = vm.intrinsics.array_proto;
    header.elements = Some(vm.heap.alloc_elements(kind));
    let object = vm.rooted_alloc_object(SlabClass::Class0, header);
    Value::from_object(object)
}

pub(crate) fn template_concat_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Value, JsError> {
    let first = base + usize::from(start);
    if let Some(parts) = vm.regs.get(first..first + usize::from(count))
        && let Some(text) = vm.heap.strings.short_template(parts)
    {
        return Ok(Value::from_string(text));
    }
    let values = collect_window_values(vm, base, start, count);
    let mut result: Option<StringId> = None;
    for value in values {
        let base = vm.enter_roots();
        vm.root_temp(value);
        if let Some(left) = result {
            vm.root_temp(Value::from_string(left));
        }
        let converted = ops::to_string_value_with_host(vm, host, value);
        vm.exit_roots(base);
        let text = converted?;
        let Some(id) = text.as_string() else {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "string conversion failed",
            ));
        };
        result = Some(match result {
            Some(left) => vm.heap.strings.concat(left, id)?,
            None => id,
        });
    }
    let value = result.map_or(Value::from_string(StringId::EMPTY), Value::from_string);
    Ok(value)
}

fn span_at(spans: &[Span], index: usize) -> Span {
    spans.get(index).copied().unwrap_or_default()
}

fn instruction_words(op: Opcode) -> usize {
    match op {
        Opcode::Ext
        | Opcode::BinaryConst
        | Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp
        | Opcode::CmpJmp
        | Opcode::CmpImmJmp
        | Opcode::CmpPrimJmp
        | Opcode::SetGlobalSlot => 2,
        _ => 1,
    }
}

fn default_guard_end(body: &ChunkBody, pc: usize, cmp: u8) -> Option<usize> {
    let func_span = body.source_span;
    let code = &body.code;
    let spans = &body.spans;
    let eq = *code.get(pc + 1)?;
    if span_at(spans, pc + 1) != func_span
        || decode_op(eq) != Opcode::StrictEq
        || decode_a(eq) != cmp
        || decode_c(eq) != cmp
    {
        return None;
    }
    let jmp = *code.get(pc + 2)?;
    if span_at(spans, pc + 2) != func_span {
        return None;
    }
    if decode_op(jmp) == Opcode::JmpIfFalse && decode_a(jmp) == cmp {
        let target = pc as i64 + 3 + i64::from(decode_sbx(jmp));
        return usize::try_from(target).ok();
    }
    if decode_op(jmp) == Opcode::JmpIfTrue
        && decode_a(jmp) == cmp
        && decode_bx(jmp) == 1
        && let Some(&tail) = code.get(pc + 3)
        && span_at(spans, pc + 3) == func_span
        && decode_op(tail) == Opcode::Jmp
    {
        let target = pc as i64 + 4 + i64::from(decode_sjx(tail));
        return usize::try_from(target).ok();
    }
    None
}

fn next_func_span_pc(body: &ChunkBody, start: usize) -> Option<usize> {
    let func_span = body.source_span;
    let mut pc = start;
    while pc < body.code.len() {
        let op = decode_op(body.code[pc]);
        if span_at(&body.spans, pc) == func_span {
            return Some(pc);
        }
        pc += instruction_words(op);
    }
    None
}

fn is_implicit_return(body: &ChunkBody, pc: usize) -> bool {
    let len = body.code.len();
    if pc + 1 >= len || span_at(&body.spans, pc + 1) != body.source_span {
        return false;
    }
    let word = body.code[pc];
    decode_op(word) == Opcode::LoadPrim
        && decode_bx(word) == PrimKind::Undefined as u16
        && decode_op(body.code[pc + 1]) == Opcode::Return
}

/// Finds the pc of the first generator body instruction after its parameter prologue.
pub(super) fn prologue_end_pc(body: &ChunkBody) -> usize {
    let func_span = body.source_span;
    if func_span == Span::default() {
        return 0;
    }
    let len = body.code.len();
    let mut pc = 0usize;
    while pc < len {
        let word = body.code[pc];
        let op = decode_op(word);
        if span_at(&body.spans, pc) != func_span {
            if let Some(next) = next_func_span_pc(body, pc)
                && !is_implicit_return(body, next)
            {
                pc = next;
                continue;
            }
            return pc;
        }
        if op == Opcode::LoadPrim && decode_bx(word) == PrimKind::Undefined as u16 {
            let cmp = decode_a(word);
            if let Some(target) = default_guard_end(body, pc, cmp)
                && target > pc
                && target <= len
            {
                pc = target;
                continue;
            }
        }
        pc += instruction_words(op);
    }
    len
}

fn build_prologue_chunk(
    vm: &mut Vm,
    original: ChunkId,
    prefix_end: usize,
) -> Result<ChunkId, JsError> {
    let body = vm
        .chunks
        .get(original)
        .and_then(|entry| entry.as_resident())
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "generator chunk is not resident"))?;
    let end = prefix_end.min(body.code.len());
    let mut code = Vec::with_capacity(end + 3);
    code.extend_from_slice(&body.code[..end]);
    code.push(encode_abx(Opcode::Ext, ExtOp::Yield as u8, 0));
    code.push(0);
    code.push(encode_abx(Opcode::Return, 0, 0));
    let mut spans = Vec::with_capacity(end + 3);
    for index in 0..end {
        spans.push(span_at(&body.spans, index));
    }
    spans.push(body.source_span);
    spans.push(body.source_span);
    spans.push(body.source_span);
    let chunk = ChunkBody {
        name: body.name,
        flags: ChunkFlags(body.flags.0 | PROLOGUE_CHUNK_FLAG),
        param_count: body.param_count,
        length: body.length,
        max_regs: body.max_regs,
        code,
        consts: body.consts.clone(),
        atoms: body.atoms.clone(),
        ics: body.ics.clone(),
        pics: body.pics.clone(),
        upvalues: body.upvalues.clone(),
        handlers: body.handlers.clone(),
        child_chunks: body.child_chunks.clone(),
        spans,
        source_span: body.source_span,
        text_span: Span::default(),
        expected_slots: body.expected_slots,
        ctor_samples: body.ctor_samples,
    };
    let text = vm.chunks.get(original).and_then(|entry| entry.text.clone());
    let id = vm.chunks.push(chunk);
    if let Some(entry) = vm.chunks.get_mut(id) {
        entry.text = text;
    }
    Ok(id)
}

fn chunk_id_from_value(value: Value) -> Option<ChunkId> {
    let raw = u32::try_from(value.as_i32()?).ok()?;
    core::num::NonZeroU32::new(raw).map(ChunkId::new)
}

/// Returns a cached chunk that executes only the generator parameter prologue.
pub(super) fn cached_prologue_chunk(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    original: ChunkId,
    prefix_end: usize,
) -> Result<ChunkId, JsError> {
    let key = i32::try_from(original.0.get())
        .map_err(|_| JsError::new(ErrorKind::InternalError, "generator chunk id out of range"))?;
    let atom = vm.atoms.intern(PROLOGUE_CACHE_GLOBAL);
    let base = vm.enter_roots();
    let cache = match vm.global_binding(atom).map(|binding| binding.value) {
        Some(value) if value.is_object() => value,
        _ => {
            let created = array_from_values(vm, &[]);
            vm.root_temp(created);
            vm.declare_global(atom, created, true);
            created
        }
    };
    vm.root_temp(cache);
    let outcome = (|| -> Result<ChunkId, JsError> {
        let existing = property::get_element(vm, host, cache, Value::from_i32(key))?;
        if let Some(id) = chunk_id_from_value(existing) {
            return Ok(id);
        }
        let built = build_prologue_chunk(vm, original, prefix_end)?;
        let built_key = i32::try_from(built.0.get()).map_err(|_| {
            JsError::new(ErrorKind::InternalError, "prologue chunk id out of range")
        })?;
        property::set_element(
            vm,
            host,
            cache,
            Value::from_i32(key),
            Value::from_i32(built_key),
            false,
        )?;
        Ok(built)
    })();
    vm.exit_roots(base);
    outcome
}

/// Runs a generator parameter prologue to its marker yield or completion.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_prologue_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    chunk: ChunkId,
    gen_id: Option<ObjectId>,
    this: Value,
    args: &[Value],
    guarded: bool,
) -> Result<(), JsError> {
    if !guarded {
        let Some(guard) = crate::vm::NativeCallGuard::enter(vm) else {
            return Err(JsError::new(
                ErrorKind::RangeError,
                crate::vm::call::ERR_MAX_STACK,
            ));
        };
        let vm = &mut *guard.vm;
        return run_prologue_frame_inner(vm, host, closure, chunk, gen_id, this, args);
    }
    run_prologue_frame_inner(vm, host, closure, chunk, gen_id, this, args)
}
fn run_prologue_frame_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    chunk: ChunkId,
    gen_id: Option<ObjectId>,
    this: Value,
    args: &[Value],
) -> Result<(), JsError> {
    let frames_len = vm.frames.len();
    let handles_len = vm.handle_stack.len();
    let (max_regs, strict) = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .map_or((1, false), |body| {
            (
                usize::from(body.max_regs).max(1).max(args.len() + 1),
                body.flags.has(ChunkFlags::STRICT),
            )
        });
    crate::vm::call::push_invoke_frame(vm, closure, chunk, max_regs, strict, this, args)?;
    if let Some(gen_id) = gen_id {
        let cold_idx = vm.cold_frames.len() as u16;
        let mut cold = CallFrameCold::new();
        cold.dynamic_env = Some(gen_id);
        vm.cold_frames.push(cold);
        if let Some(frame) = vm.frames.last_mut() {
            frame.flags |= FRAME_HAS_COLD;
            frame.cold_idx = cold_idx;
        }
    }
    while let RunStep::TierUpYield = vm.run_u32(host) {}
    let outcome = if let Some(error) = vm.pending_error.take() {
        vm.pending_throw = None;
        Err(error)
    } else if let Some(value) = vm.pending_throw.take() {
        Err(crate::vm::exception::thrown_to_error(vm, host, value))
    } else {
        Ok(())
    };
    while vm.frames.len() > frames_len {
        crate::vm::call::pop_frame_for_unwind(vm);
    }
    vm.handle_stack.truncate(handles_len);
    outcome
}

#[cfg(test)]
mod tests {
    #[test]
    fn spread_respects_overridden_array_iterator() {
        assert_eq!(
            crate::eval_fresh(
                "const a = [1, 2]; a[Symbol.iterator] = function*() { yield 9; }; [...a].join(',')"
            )
            .expect("own iterator"),
            "9"
        );
        assert_eq!(
            crate::eval_fresh("[...[1, 2]].join(',')").expect("dense array"),
            "1,2"
        );
    }
}
