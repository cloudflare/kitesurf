// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generator parameter-prologue execution, spread flattening, and array builders.

use core::ops::Range;

use smallvec::SmallVec;

use super::*;
use crate::builtins::array_ops::kind_from_values;
use crate::error::JsError;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, ExtOp, Opcode, Prologue, SpanTable, encode_abx};
use crate::error::Span;
use crate::shape::PropertyFlags;

pub(super) const PROLOGUE_CHUNK_FLAG: u16 = 1 << 15;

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

const DENSE_SPREAD_CHUNK: u64 = 1024;

fn range_error() -> JsError {
    JsError::new(ErrorKind::RangeError, "Invalid array length")
}

/// Reserves room for `added` values, failing as an array that is too long would.
fn reserve_spread(out: &mut Vec<Value>, added: usize) -> Result<(), JsError> {
    let Some(total) = out.len().checked_add(added) else {
        return Err(range_error());
    };
    if total > u32::MAX as usize {
        return Err(range_error());
    }
    out.try_reserve(added).map_err(|_| range_error())
}

/// Dense elements are copied in bulk, so charge one step per 1024 of them and keep small
/// spreads free.
pub(crate) fn charge_dense_spread(vm: &mut Vm, len: usize) -> Result<(), JsError> {
    let chunks = len as u64 / DENSE_SPREAD_CHUNK;
    if chunks > 0 {
        vm.charge_work(chunks * crate::vm::NATIVE_WORK_PER_STEP)?;
    }
    Ok(())
}

fn push_rooted(vm: &mut Vm, out: &mut Vec<Value>, value: Value) {
    if value.is_gc_managed() {
        vm.root_temp(value);
    }
    out.push(value);
}

fn flatten_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    // A hole can have an inherited getter, which can change the length.
    let mut index = 0u32;
    while index < property::array_length(vm, id) {
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        reserve_spread(out, 1)?;
        let item = property::get_element(vm, host, value, Value::from_number(f64::from(index)))?;
        push_rooted(vm, out, item);
        index += 1;
    }
    Ok(())
}

fn flatten_string(vm: &mut Vm, id: StringId, out: &mut Vec<Value>) -> Result<(), JsError> {
    let mut cursor = 0;
    while let Some((piece, next_cursor)) = vm.heap.strings.next_code_point(id, cursor) {
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        reserve_spread(out, 1)?;
        push_rooted(vm, out, Value::from_string(piece));
        cursor = next_cursor;
    }
    Ok(())
}

fn flatten_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    vm.root_temp(iterator);
    vm.root_temp(next);
    let generator = resume::original(vm, iterator, next);
    loop {
        if let Some(generator) = generator
            && resume::collect(vm, host, generator, out)?
        {
            return Ok(());
        }
        let item = match builtin::advance_builtin(vm, host, iterator, next)? {
            Some(item) => item,
            None => {
                let (item, done) = protocol_step(vm, host, iterator, next)?;
                (!done).then_some(item)
            }
        };
        let Some(item) = item else {
            return Ok(());
        };
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
        reserve_spread(out, 1)?;
        push_rooted(vm, out, item);
    }
}

static EMPTY_ELEMENTS: ElementsKind = ElementsKind::Empty;

/// The elements of a plain array that has them all. A missing one may be inherited, and an
/// array without a shape can have some of them as properties.
fn complete_elements(vm: &mut Vm, id: ObjectId) -> Option<&ElementsKind> {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT || !builtin::is_plain_array(vm, id) {
        return None;
    }
    let Some(elements) = header.elements else {
        return Some(&EMPTY_ELEMENTS);
    };
    let kind = vm.heap.elements.get(elements)?;
    match kind {
        ElementsKind::Sparse(_) => None,
        ElementsKind::PackedValues(data) if data.iter().any(|item| item.is_empty()) => None,
        _ => Some(kind),
    }
}

/// The items of an array that iterates as it did before any page script ran, or `None` when
/// reading the items could run page code.
pub fn plain_array_items(vm: &mut Vm, value: Value) -> Option<Vec<Value>> {
    let mut items = Vec::new();
    complete_elements(vm, value.as_object()?)?.append_to(&mut items);
    Some(items)
}

fn flatten_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &[Value],
) -> Result<Vec<Value>, JsError> {
    let base = vm.enter_roots();
    for &value in values {
        vm.root_temp(value);
    }
    let outcome = flatten_values_inner(vm, host, values);
    vm.exit_roots(base);
    outcome
}

/// Whether nothing has changed how `id` iterates as a `Set`.
/// Requires untouched `Set.prototype[Symbol.iterator]`, `SetIterator.next`, and no `return`.
pub(crate) fn is_plain_set(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Set
        && header.proto == vm.intrinsics.set_proto
        && (header.shape == ShapeId::EMPTY
            || crate::builtins::object::own_entry(vm, id, iterator_atom()).is_none())
        && builtin::set_is_intact(vm)
}

fn flatten_plain_set(
    vm: &mut Vm,
    id: ObjectId,
    root_items: bool,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    let payload = vm.heap.header(id).payload as u32;
    let Some(table) = vm.heap.sets.get_raw(payload) else {
        return Ok(());
    };
    let added = table.len();
    if added == 0 {
        return Ok(());
    }
    let start = out.len();
    reserve_spread(out, added)?;
    let entries = table.entries();
    if added == entries.len() {
        out.extend_from_slice(entries);
    } else {
        out.extend(entries.iter().copied().filter(|value| !value.is_empty()));
    }
    charge_dense_spread(vm, added)?;
    for &item in out[start..].iter().filter(|_| root_items) {
        if item.is_gc_managed() {
            vm.root_temp(item);
        }
    }
    Ok(())
}

/// Copies a plain `Set` into a fresh dense array when its length fits dense storage.
/// Caller must keep `id` rooted so its entries stay alive across the array allocation.
pub(crate) fn clone_plain_set_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> Result<Option<Value>, JsError> {
    let mut payload = vm.heap.header(id).payload as u32;
    let len = vm.heap.sets.get_raw(payload).map_or(0, |table| table.len());
    if len == 0 {
        return Ok(Some(new_array(vm, ElementsKind::Empty)));
    }
    if len > crate::builtins::MAX_DENSE_ARRAY_LEN as usize {
        return Ok(None);
    }
    charge_dense_spread(vm, len)?;
    if len >= LARGE_SPREAD_ELEMENTS as usize {
        vm.safe_point(host);
        if !is_plain_set(vm, id) {
            return Ok(None);
        }
        payload = vm.heap.header(id).payload as u32;
    }
    let kind = {
        let Some(table) = vm.heap.sets.get_raw(payload) else {
            return Ok(Some(new_array(vm, ElementsKind::Empty)));
        };
        let entries = table.entries();
        if table.len() == entries.len() {
            kind_from_values(entries)
        } else {
            let mut live: SmallVec<[Value; 8]> = SmallVec::with_capacity(table.len());
            live.extend(entries.iter().copied().filter(|value| !value.is_empty()));
            kind_from_values(&live)
        }
    };
    Ok(Some(new_array(vm, kind)))
}

fn flatten_values_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &[Value],
) -> Result<Vec<Value>, JsError> {
    let mut out = Vec::new();
    for &value in values {
        if let Some(id) = value.as_string() {
            flatten_string(vm, id, &mut out)?;
            continue;
        }
        let Some(id) = value.as_object() else {
            return Err(known_error::value_not_iterable(vm, value));
        };
        if let Some(kind) = complete_elements(vm, id) {
            let added = kind.len() as usize;
            let start = out.len();
            reserve_spread(&mut out, added)?;
            kind.append_to(&mut out);
            charge_dense_spread(vm, added)?;
            // The iterator of a later value may remove these from the array.
            // Until then the array keeps them alive.
            for &item in out[start..].iter().filter(|_| values.len() > 1) {
                if item.is_gc_managed() {
                    vm.root_temp(item);
                }
            }
        } else if builtin::is_plain_array(vm, id) {
            flatten_array(vm, host, value, id, &mut out)?;
        } else if is_plain_set(vm, id) {
            flatten_plain_set(vm, id, values.len() > 1, &mut out)?;
        } else {
            let (iterator, next) = get_iterator(vm, host, value)?;
            flatten_iterator(vm, host, iterator, next, &mut out)?;
        }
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
    let start = base + usize::from(start);
    let window = vm.regs.get(start..start + usize::from(count));
    let values: SmallVec<[Value; 8]> = window.unwrap_or(&[]).into();
    flatten_values(vm, host, &values)
}

pub(crate) fn spread_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<Value>, JsError> {
    flatten_values(vm, host, &[value])
}

/// Minimum plain-array spread length that checks for a due collection before cloning. Prevents a
/// quiet loop's long check stride from delaying collection across repeated megabyte copies.
const LARGE_SPREAD_ELEMENTS: u32 = 16_384;

/// Creates an array from what the registers iterate over. The copy of a single plain array
/// keeps the compact form of its elements.
pub(crate) fn array_from_spread(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Value, JsError> {
    let only = (count == 1).then(|| vm.regs.get(base + usize::from(start)));
    let source = only.flatten().and_then(|value| value.as_object());
    if let Some(kind) = source.and_then(|id| complete_elements(vm, id)) {
        let len = kind.len();
        if len < LARGE_SPREAD_ELEMENTS {
            let kind = kind.clone();
            charge_dense_spread(vm, len as usize)?;
            return Ok(new_array(vm, kind));
        }
        charge_dense_spread(vm, len as usize)?;
        vm.safe_point(host);
        let source = vm
            .regs
            .get(base + usize::from(start))
            .and_then(|value| value.as_object());
        if let Some(kind) = source.and_then(|id| complete_elements(vm, id)) {
            let kind = kind.clone();
            return Ok(new_array(vm, kind));
        }
    }
    if let Some(id) = source
        && is_plain_set(vm, id)
        && let Some(array) = clone_plain_set_array(vm, host, id)?
    {
        return Ok(array);
    }
    let values = spread_arguments(vm, host, base, start, count)?;
    Ok(array_from_values(vm, &values))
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
        if value.is_gc_managed() {
            vm.root_temp(value);
        }
    }
    let array = new_array(vm, kind_from_values(values));
    vm.exit_roots(base_roots);
    array
}

/// Reads the values where the literal computed them. They stay in their registers until the
/// array holds them, so they need neither a copy nor roots of their own.
pub(crate) fn array_from_window(vm: &mut Vm, base: usize, start: u8, count: u8) -> Value {
    let start = base + usize::from(start);
    array_from_registers(vm, start..start + usize::from(count))
}

/// Builds a dense array by copying one packed primitive literal from `chunk`.
/// Fuel is charged before cloning so tight loops cannot bypass the work budget.
pub(crate) fn array_from_const(
    vm: &mut Vm,
    chunk: ChunkId,
    index: usize,
) -> Result<Value, JsError> {
    let len = {
        let body = vm.chunk_body(chunk)?;
        let Some(entry) = body.const_arrays().get(index) else {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "const array out of range",
            ));
        };
        entry.len()
    };
    vm.charge_work(len as u64)?;
    let kind = vm
        .chunk_body(chunk)?
        .const_arrays()
        .get(index)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "const array out of range"))?
        .to_elements_kind();
    Ok(new_array(vm, kind))
}

pub(crate) fn array_from_registers(vm: &mut Vm, range: Range<usize>) -> Value {
    let kind = kind_from_values(vm.regs.get(range).unwrap_or(&[]));
    new_array(vm, kind)
}

/// Creates an array of `kind`. Something else must keep the values alive until this returns,
/// because the array is allocated after its elements.
pub(crate) fn new_array(vm: &mut Vm, kind: ElementsKind) -> Value {
    let elements = if matches!(kind, ElementsKind::Empty) {
        None
    } else {
        Some(vm.heap.alloc_elements(kind))
    };
    #[cfg(not(feature = "gc_zeal"))]
    {
        vm.heap
            .alloc_dense_array_cell(elements, vm.intrinsics.array_proto)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let mut header = ObjHeader::new(ObjectKind::Array);
        header.shape = ShapeId::DENSE_ARRAY;
        header.proto = vm.intrinsics.array_proto;
        header.elements = elements;
        Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
    }
}

/// Joins the parts of a template that are all text or numbers and short, as most are.
pub(crate) fn short_template(vm: &mut Vm, base: usize, start: u8, count: u8) -> Option<Value> {
    let first = base + usize::from(start);
    let parts = vm.regs.get(first..first + usize::from(count))?;
    let text = vm.heap.strings.short_template(parts)?;
    Some(Value::from_string(text))
}

/// Joins the parts of an addition chain when all are short ASCII primitives.
/// Returns `None` for anything that needs conversion through the host.
pub(crate) fn short_add_join(vm: &mut Vm, base: usize, start: u8, count: u8) -> Option<Value> {
    let first = base + usize::from(start);
    let parts = vm.regs.get(first..first + usize::from(count))?;
    let text = vm.heap.strings.join_add_fast(parts)?;
    Some(Value::from_string(text))
}

/// Joins all other templates. The interpreter loop has tried `short_template` before this.
pub(crate) fn template_concat_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Value, JsError> {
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
            return Err(type_error("string conversion failed"));
        };
        result = Some(match result {
            Some(left) => vm.heap.strings.concat(left, id)?,
            None => id,
        });
    }
    let value = result.map_or(Value::from_string(StringId::EMPTY), Value::from_string);
    Ok(value)
}

/// Joins an addition chain with `ToPrimitive(Default)` conversion in operand order.
/// Objects and symbols convert through the host and may throw or run page code.
pub(crate) fn add_join_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    start: u8,
    count: u8,
) -> Result<Value, JsError> {
    let values = collect_window_values(vm, base, start, count);
    let mut result: Option<StringId> = None;
    for value in values {
        let base = vm.enter_roots();
        vm.root_temp(value);
        if let Some(left) = result {
            vm.root_temp(Value::from_string(left));
        }
        let converted = ops::to_add_string(vm, host, value);
        vm.exit_roots(base);
        let text = converted?;
        let Some(id) = text.as_string() else {
            return Err(type_error("string conversion failed"));
        };
        result = Some(match result {
            Some(left) => vm.heap.strings.concat(left, id)?,
            None => id,
        });
    }
    let value = result.map_or(Value::from_string(StringId::EMPTY), Value::from_string);
    Ok(value)
}

/// Where the body of a generator function starts, and the chunk for the code before it once a
/// call has made that. `None` means that the code of the function is not in memory.
pub(super) fn prologue_of(vm: &mut Vm, chunk: ChunkId) -> Option<Prologue> {
    let entry = vm.chunks.get_mut(chunk)?;
    if entry.prologue.is_none() {
        let end = entry.as_resident()?.body_start();
        entry.prologue = Some(Box::new(Prologue { end, chunk: None }));
    }
    entry.prologue.as_deref().copied()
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
        .ok_or_else(|| internal_error("generator chunk is not resident"))?;
    let end = prefix_end.min(body.code.len());
    let mut code = Vec::with_capacity(end + 3);
    code.extend_from_slice(&body.code[..end]);
    code.push(encode_abx(Opcode::Ext, ExtOp::Yield as u8, 0));
    code.push(0);
    code.push(encode_abx(Opcode::Return, 0, 0));
    let mut spans = body.spans.unpack();
    spans.resize(end, Span::default());
    spans.resize(end + 3, body.source_span);
    let (spans, span_index) = SpanTable::pack_indexed(&spans);
    let cold = ChunkBody::pack_cold(
        body.atoms().to_vec(),
        body.handlers().into(),
        body.child_chunks().to_vec(),
        body.const_arrays().into(),
        span_index,
        0,
    );
    let chunk = ChunkBody {
        name: body.name,
        inferred_name: body.inferred_name,
        flags: ChunkFlags(body.flags.0 | PROLOGUE_CHUNK_FLAG),
        param_count: body.param_count,
        length: body.length,
        max_regs: body.max_regs,
        code: code.into_boxed_slice(),
        consts: body.consts.clone(),
        ics: body.ics.clone(),
        ic_atoms: body.ic_atoms.clone(),
        pics: body.pics.clone(),
        upvalues: body.upvalues.clone(),
        spans,
        source_span: body.source_span,
        cold,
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

/// Returns the chunk that executes only the generator parameter prologue. It exists once per
/// function, because calls would otherwise fill the memory with copies.
pub(super) fn prologue_chunk(
    vm: &mut Vm,
    original: ChunkId,
    prologue: Prologue,
) -> Result<ChunkId, JsError> {
    if let Some(chunk) = prologue.chunk {
        return Ok(chunk);
    }
    let built = build_prologue_chunk(vm, original, prologue.end as usize)?;
    if let Some(entry) = vm.chunks.get_mut(original) {
        entry.prologue = Some(Box::new(Prologue {
            chunk: Some(built),
            ..prologue
        }));
    }
    Ok(built)
}

/// Runs a generator parameter prologue to its marker yield or completion.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_prologue_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    chunk: ChunkId,
    gen_id: ObjectId,
    this: Value,
    args: &[Value],
    guarded: bool,
) -> Result<(), JsError> {
    if !guarded {
        let Some(guard) = crate::vm::NativeCallGuard::enter(vm) else {
            return Err(stack_error());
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
    gen_id: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<(), JsError> {
    let frames_len = vm.frames.len();
    let handles_len = vm.handle_stack.len();
    crate::vm::call::push_invoke_frame(vm, closure, chunk, this, args)?;
    vm.clear_leftovers(args.len());
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new();
    cold.dynamic_env = Some(gen_id);
    vm.cold_frames.push(cold);
    if let Some(frame) = vm.frames.last_mut() {
        frame.add_flags(FRAME_HAS_COLD);
        frame.set_cold_idx(cold_idx);
    }
    while let RunStep::TierUpYield = vm.run_bytecode(host) {}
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

    #[test]
    fn the_parameters_of_a_generator_are_read_at_the_call() {
        for (head, args, expected) in [
            ("{ a }", "null", "TypeError"),
            ("[a]", "{}", "TypeError"),
            ("{ a = x() }", "{}", "ReferenceError"),
            ("[{ a }] = [null]", "", "TypeError"),
            ("{ a } = null, b = log.push(1)", "", "TypeError"),
            ("...[a = x()]", "", "ReferenceError"),
            (
                "a, { b = log.push(a) }, c = (() => a)()",
                "7, {}",
                "1;7,1,7",
            ),
            (
                "[a, ...b], { c, ...d }",
                "[1, 2, 3], { c: 4, e: 5 }",
                "0;1,2,3,4,5",
            ),
        ] {
            for kind in [
                "function*",
                "async function*",
                "({ async *m",
                "class { static *m",
            ] {
                let body = "{ if (0) yield; return [a, b, c, typeof d === 'object' ? d.e : d] }";
                let (open, close) = match kind {
                    "({ async *m" => ("({ async *m", "}).m"),
                    "class { static *m" => ("(class { static *m", "}).m"),
                    _ => (kind, ""),
                };
                let source = format!(
                    "var log = [], b, c, d; const g = {open}({head}) {body}{close};
                     let it; try {{ it = g({args}) }} catch (e) {{ log = e.name }}
                     typeof log === 'string' ? log : log.length + ';'
                         + ('next' in it && !g.toString().includes('async')
                             ? it.next().value.flat().filter((x) => x !== undefined).join() : '')"
                );
                let result = crate::eval_fresh(&source).unwrap_or_else(|e| panic!("{source}: {e}"));
                let expected = match kind.contains("async") {
                    true => expected.split_inclusive(';').next().unwrap(),
                    false => expected,
                };
                assert_eq!(result, expected, "{source}");
            }
        }
    }

    #[test]
    fn an_endless_iterator_uses_up_the_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let endless = "[...{ [Symbol.iterator]: () => ({ next: () => ({}) }) }]";
        let error = engine.eval_script(endless).expect_err("endless");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spreading_a_large_sparse_array_runs_out_of_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let source = "var a = []; a.length = 5000000; [...a].length";
        let error = engine.eval_script(source).expect_err("sparse spread");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spreading_a_long_string_uses_up_the_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let source = "[...'x'.repeat(5000)].length";
        let error = engine.eval_script(source).expect_err("long string spread");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spread_reads_what_a_hole_inherits() {
        let inherited =
            "Array.prototype[1] = 'p'; const a = [0, , 2]; [...a, Math.max(...[1, , 3])].join()";
        assert_eq!(crate::eval_fresh(inherited).as_deref(), Ok("0,p,2,NaN"));
        let shrinks = "const a = [0, , 2, 3]; Object.defineProperty(Array.prototype, 1,
            { get() { a.length = 3; return 'g' } }); [...a].join()";
        assert_eq!(crate::eval_fresh(shrinks).as_deref(), Ok("0,g,2"));
        let holes = "const seen = []; for (const x of [1, , 3]) seen.push(String(x)); seen.join()";
        assert_eq!(crate::eval_fresh(holes).as_deref(), Ok("1,undefined,3"));
    }
}
