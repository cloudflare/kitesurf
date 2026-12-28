// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Array methods with a compiled callback, and copies of dense arrays.
use super::*;
use crate::builtins::date_math as dm;
use crate::builtins::number_ops::{INT_DIGITS, int_digits};

/// The well-known `Symbol.isConcatSpreadable` atom.
const SPREADABLE: Atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_IS_CONCAT_SPREADABLE);

/// `array.map(f)` and the like, where `f` is compiled: `kind` says which, `native` is the builtin
/// for everything else.
#[unsafe(no_mangle)]
pub extern "C" fn h_each(at: u32, argc: u32, kind: u32, native: u32) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    rt().helper_calls[17] += 1;
    let at = at as usize;
    let done = if kind >= 8 {
        each_rev(vm, host, at, argc as usize, kind)
    } else {
        each(vm, host, at, argc as usize, kind)
    };
    if let Some(bits) = done {
        return bits;
    }
    let args: smallvec::SmallVec<[Value; 8]> = vm.regs[at + 2..at + 2 + argc as usize].into();
    let Some(f) = vm.natives.get(native as usize).copied() else {
        return SENTINEL;
    };
    // Array methods have no state, so the function object does not matter.
    native_result(f.invoke(vm, host, vm.regs[at + 1], &args))
}
/// Reads element `idx` of an array whose storage changed during a callback, else `EMPTY`.
#[unsafe(no_mangle)]
pub extern "C" fn h_each_get(array: u64, idx: u32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(array).as_object() else {
        return Value::EMPTY.to_bits();
    };
    vm.heap
        .elements_of(id)
        .and_then(|e| vm.heap.elements.get(e))
        .and_then(|kind| kind.get(idx))
        .unwrap_or(Value::EMPTY)
        .to_bits()
}
/// Allocates the result array of `map` when the array has a plain species, else 0.
#[unsafe(no_mangle)]
pub extern "C" fn h_each_map_new(array: u64, len: u32) -> u64 {
    let _awake = awake();
    let vm = vm();
    rt().helper_calls[22] += 1;
    if !plain_species_of(vm, Value::from_bits(array)) {
        return 0;
    }
    if len == 0 && super::clean_array_species(vm) {
        *super::array_species_epoch() = vm.heap.shapes.global_proto_epoch();
    }
    new_array(vm, vec![Value::EMPTY; len as usize])
}
/// Allocates the result array of `filter` when the array has a plain species, else 0.
#[unsafe(no_mangle)]
pub extern "C" fn h_each_filter_new(array: u64) -> u64 {
    let _awake = awake();
    let vm = vm();
    if !plain_species_of(vm, Value::from_bits(array)) {
        return 0;
    }
    if *super::array_species_epoch() != vm.heap.shapes.global_proto_epoch()
        && super::clean_array_species(vm)
    {
        *super::array_species_epoch() = vm.heap.shapes.global_proto_epoch();
    }
    let elem = vm
        .heap
        .alloc_elements(ElementsKind::PackedValues(Vec::with_capacity(8)));
    let mut h = ObjHeader::new(ObjectKind::Array);
    h.shape = ShapeId::DENSE_ARRAY;
    h.proto = vm.intrinsics.array_proto;
    h.elements = Some(elem);
    let arr = vm.heap.alloc_object(SlabClass::Class0, h);
    Value::from_object(arr).to_bits()
}
/// Appends `value` to the result array of `filter`.
#[unsafe(no_mangle)]
pub extern "C" fn h_each_filter_push(out: u64, value: u64) {
    let vm = vm();
    let value = Value::from_bits(value);
    let Some(id) = Value::from_bits(out).as_object() else {
        return;
    };
    let header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_SHARED_ELEMENTS != 0 {
        return;
    }
    let Some(e) = header.elements else {
        return;
    };
    if let Some(mut slot) = vm.heap.elements.get_mut(e)
        && let ElementsKind::PackedValues(list) = &mut *slot
    {
        list.push(value);
    }
}
/// Packs the result of `map` into packed numbers when every element is a number.
#[unsafe(no_mangle)]
pub extern "C" fn h_each_pack(result: u64) {
    let vm = vm();
    rt().helper_calls[23] += 1;
    let Some(id) = Value::from_bits(result).as_object() else {
        return;
    };
    let header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_SHARED_ELEMENTS != 0 {
        return;
    }
    let Some(e) = header.elements else {
        return;
    };
    let Some(mut slot) = vm.heap.elements.get_mut(e) else {
        return;
    };
    if let ElementsKind::PackedValues(out) = &*slot {
        let packed = if out.is_empty() {
            ElementsKind::Empty
        } else {
            crate::builtins::array_ops::kind_from_values(out)
        };
        if !matches!(packed, ElementsKind::PackedValues(_)) {
            *slot = packed;
        }
    }
}
/// A compiled callback and the register window that `Map`/`Set.prototype.forEach` reuses.
struct FastForEach {
    f: u32,
    callback: ObjectId,
    this: Value,
    params: usize,
    max_regs: usize,
    counts: bool,
    entry: u32,
}
/// The values and position of one `Map` or `Set` `forEach` walk.
struct CollWalk {
    collection: Value,
    callback: Value,
    this_arg: Value,
    payload: u32,
    is_map: bool,
}
impl CollWalk {
    /// The next `(value, key)` or `(value, value)` argument pair of the live table.
    #[inline]
    fn next(&self, vm: &mut Vm, cursor: &mut u64) -> Option<(Value, Value)> {
        if self.is_map {
            let (key, value) = crate::builtins::collections::keyed::next_entry::<(Value, Value)>(
                vm,
                self.payload,
                cursor,
            )?;
            Some((value, key))
        } else {
            let value =
                crate::builtins::collections::keyed::next_entry::<Value>(vm, self.payload, cursor)?;
            Some((value, value))
        }
    }
}
/// `map.forEach(fn, thisArg)` when `is_map`, else `set.forEach(fn, thisArg)`.
#[unsafe(no_mangle)]
pub extern "C" fn h_coll_for_each(
    collection: u64,
    callback: u64,
    this_arg: u64,
    is_map: i32,
) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    let (collection, callback, this_arg) = (
        Value::from_bits(collection),
        Value::from_bits(callback),
        Value::from_bits(this_arg),
    );
    let base = vm.enter_roots();
    vm.root_temp(collection);
    vm.root_temp(callback);
    vm.root_temp(this_arg);
    let result = coll_for_each(vm, host, collection, callback, this_arg, is_map != 0);
    vm.exit_roots(base);
    match result {
        Ok(bits) => bits,
        Err(error) => native_result(Err(error)),
    }
}
/// `callee.apply(this_arg, arg_list)` for a call from compiled code.
#[unsafe(no_mangle)]
pub extern "C" fn h_apply_args(callee: u64, this_arg: u64, arg_list: u64) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    let (callee, this_arg, arg_list) = (
        Value::from_bits(callee),
        Value::from_bits(this_arg),
        Value::from_bits(arg_list),
    );
    let base = vm.enter_roots();
    vm.root_temp(callee);
    vm.root_temp(this_arg);
    vm.root_temp(arg_list);
    let result = apply_args(vm, host, callee, this_arg, arg_list);
    vm.exit_roots(base);
    match result {
        Ok(value) => value.to_bits(),
        Err(error) => native_result(Err(error)),
    }
}
/// Applies `callee` like `Function.prototype.apply`, with the plain-array fast path.
fn apply_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this_arg: Value,
    arg_list: Value,
) -> crate::builtins::R<Value> {
    if !crate::vm::is_callable(vm, callee) {
        let message = crate::builtins::function::non_callable_message(vm, "apply", callee);
        return Err(crate::builtins::err(
            crate::error::ErrorKind::TypeError,
            &message,
        ));
    }
    if arg_list.is_nullish() {
        return invoke_applied(vm, host, callee, this_arg, &[]);
    }
    if let Some((buf, len)) = dense_arg_list(vm, arg_list) {
        return invoke_applied(vm, host, callee, this_arg, &buf[..len]);
    }
    let list = crate::builtins::proxy::create_list_from_array_like(vm, host, arg_list, false)?;
    invoke_applied(vm, host, callee, this_arg, &list)
}
/// Calls `callee` with `this_arg` and `args`, as `Function.prototype.apply` does.
fn invoke_applied(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this_arg: Value,
    args: &[Value],
) -> crate::builtins::R<Value> {
    vm.call_value(callee, this_arg, args, host)
}
/// Copies up to eight arguments of a plain dense array, or `None` to read it as array-like.
fn dense_arg_list(vm: &Vm, arg_list: Value) -> Option<([Value; 8], usize)> {
    let id = arg_list.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.flags & crate::heap::FLAG_EXOTIC != 0
    {
        return None;
    }
    let mut buf = [Value::UNDEFINED; 8];
    let kind = header.elements.and_then(|e| vm.heap.elements.get(e));
    let len = match kind {
        None | Some(ElementsKind::Empty) => 0,
        Some(ElementsKind::PackedI32(data)) if data.len() <= 8 => {
            for (slot, &item) in buf.iter_mut().zip(data.iter()) {
                *slot = Value::from_i32(item);
            }
            data.len()
        }
        Some(ElementsKind::PackedF64(data)) if data.len() <= 8 => {
            for (slot, &item) in buf.iter_mut().zip(data.iter()) {
                *slot = Value::from_number(item);
            }
            data.len()
        }
        Some(ElementsKind::PackedValues(data))
            if data.len() <= 8 && !data.iter().any(|v| v.is_empty()) =>
        {
            buf[..data.len()].copy_from_slice(data);
            data.len()
        }
        _ => return None,
    };
    Some((buf, len))
}
/// The `Map` or `Set` data index of `collection`, or the incompatible receiver error.
fn coll_receiver_payload(vm: &mut Vm, collection: Value, is_map: bool) -> crate::builtins::R<u32> {
    let (kind, payload) = collection
        .as_object()
        .map(|id| vm.heap.kind_payload_of(id))
        .unwrap_or((ObjectKind::Free, 0));
    let expected = if is_map {
        ObjectKind::Map
    } else {
        ObjectKind::Set
    };
    if kind != expected {
        return Err(incompatible_receiver(vm, collection, is_map));
    }
    Ok(payload)
}
/// The error for a collection method called with a receiver of another kind.
#[cold]
#[inline(never)]
fn incompatible_receiver(vm: &Vm, this: Value, is_map: bool) -> crate::error::JsError {
    let method = if is_map {
        "Map.prototype.forEach"
    } else {
        "Set.prototype.forEach"
    };
    let message = format!(
        "Method {method} called on incompatible receiver {}",
        crate::builtins::describe::value_text(vm, this)
    );
    crate::builtins::err(crate::error::ErrorKind::TypeError, &message)
}
/// The error for a `forEach` callback that is not callable.
#[cold]
#[inline(never)]
fn not_function_error(vm: &Vm, value: Value) -> crate::error::JsError {
    let message = format!(
        "{} is not a function",
        crate::builtins::describe::call_site_text(vm, value)
    );
    crate::builtins::err(crate::error::ErrorKind::TypeError, &message)
}
/// Runs `forEach` for a collection with `callback`, compiled callback first, else `call_value`.
fn coll_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    collection: Value,
    callback: Value,
    this_arg: Value,
    is_map: bool,
) -> crate::builtins::R<u64> {
    let payload = coll_receiver_payload(vm, collection, is_map)?;
    if !crate::vm::is_callable(vm, callback) {
        return Err(not_function_error(vm, callback));
    }
    let walk = CollWalk {
        collection,
        callback,
        this_arg,
        payload,
        is_map,
    };
    let mut cursor = 0u64;
    if let Some(bits) = fast_coll_for_each(vm, &walk, &mut cursor) {
        return Ok(bits);
    }
    for_each_entries(vm, host, &walk, &mut cursor)
}
/// Calls `callback` through the engine for each remaining entry from `cursor`.
fn for_each_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    walk: &CollWalk,
    cursor: &mut u64,
) -> crate::builtins::R<u64> {
    while let Some((a0, a1)) = walk.next(vm, cursor) {
        let args = [a0, a1, walk.collection];
        vm.call_value(walk.callback, walk.this_arg, &args, host)?;
    }
    Ok(Value::UNDEFINED.to_bits())
}
/// Checks whether `callback` can run as compiled Gale code with a fixed `this`.
fn fast_for_each_spec(vm: &mut Vm, callback: Value, this_arg: Value) -> Option<FastForEach> {
    let cb_id = callback.as_object()?;
    let (kind, _) = vm.heap.kind_payload_of(cb_id);
    let blocked = crate::heap::FLAG_CTOR | crate::builtins::function::FLAG_BOUND;
    if kind != ObjectKind::Closure || vm.heap.header(cb_id).flags & blocked != 0 {
        return None;
    }
    let chunk = crate::vm::upvalue::closure_chunk_of_id(vm, cb_id)?;
    let known = vm.gale_fn_of(chunk);
    if known < 2 {
        return None;
    }
    let f = known - 2;
    let (entry, params, max_regs, counts, single, env, strict, arrow, most, off) = {
        let r = rt();
        let m = &r.meta.fns[f as usize];
        (
            m.entry,
            m.params,
            m.max_regs,
            m.counts,
            m.single,
            m.env,
            m.strict,
            m.arrow,
            m.most,
            r.fns[f as usize].off,
        )
    };
    if entry == u32::MAX
        || off
        || usize::from(most) < 3
        || vm.frames.len() + 1 >= DEPTH_LIMIT
        || vm.native_depth >= NESTING_LIMIT
        || (single && unsafe { peek32(env + 4) } != cb_id.raw() && !vm.gale_bind(f, cb_id))
    {
        return None;
    }
    let mut this = this_arg;
    if !strict && !arrow {
        if this.is_undefined() || this.is_null() {
            this = Value::from_object(vm.global_object?);
        } else if !this.is_object() {
            return None;
        }
    }
    Some(FastForEach {
        f,
        callback: cb_id,
        this,
        params: usize::from(params),
        max_regs: usize::from(max_regs),
        counts,
        entry: rt().table_base + entry,
    })
}
/// Loops a compiled Gale callback over the collection; `None` leaves `cursor` for the caller.
fn fast_coll_for_each(vm: &mut Vm, walk: &CollWalk, cursor: &mut u64) -> Option<u64> {
    let spec = fast_for_each_spec(vm, walk.callback, walk.this_arg)?;
    let n_args = 3usize;
    let slots = spec.params.max(n_args) + 1;
    let end = vm.register_top();
    if end + spec.max_regs + spec.params.max(n_args) + 300 >= REGS_CAP {
        return None;
    }
    let depth = vm.frames.len() as u32;
    vm.claim_registers(end + slots);
    vm.regs[end..end + slots].fill(Value::UNDEFINED);
    // SAFETY: linking put functions of this type into the table.
    let run: extern "C" fn(u32, u32, u32) -> u64 =
        unsafe { core::mem::transmute(spec.entry as usize) };
    let mut calls = 0u32;
    let mut outcome = Some(Value::UNDEFINED.to_bits());
    loop {
        if rt().fns[spec.f as usize].off {
            outcome = None;
            break;
        }
        let Some((a0, a1)) = walk.next(vm, cursor) else {
            break;
        };
        let win = &mut vm.regs[end..end + slots];
        win[0] = spec.this;
        win[1] = a0;
        win[2] = a1;
        win[3] = walk.collection;
        if slots > 4 {
            win[4..].fill(Value::UNDEFINED);
        }
        if spec.counts {
            unsafe { poke32(area() + AREA_ARGC, n_args as u32) };
        }
        calls += 1;
        let bits = run(end as u32, depth, spec.callback.raw());
        if bits == SENTINEL {
            outcome = Some(SENTINEL);
            break;
        }
    }
    {
        let r = rt();
        r.fns[spec.f as usize].entered += calls;
        r.entered += calls;
    }
    give_back(&mut vm.frames, end);
    outcome
}
pub(super) fn each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    at: usize,
    argc: usize,
    kind: u32,
) -> Option<u64> {
    let array = vm.regs[at + 1];
    let id = array.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY || argc == 0 {
        return None;
    }
    let callback = vm.regs[at + 2].as_object()?;
    let mut this = if argc > 1 && kind != 6 {
        vm.regs[at + 3]
    } else {
        Value::UNDEFINED
    };
    let (k, _) = vm.heap.kind_payload_of(callback);
    if k != ObjectKind::Closure || vm.heap.header(callback).flags & crate::heap::FLAG_CTOR != 0 {
        return None;
    }
    let chunk = crate::vm::upvalue::closure_chunk_of_id(vm, callback)?;
    let f = vm.gale_fn_of(chunk);
    if f < 2 {
        return None;
    }
    let f = f - 2;
    let (m, off) = (&rt().meta.fns[f as usize], rt().fns[f as usize].off);
    if kind == 6 && m.counts && usize::from(m.most) < 4 {
        return None;
    }
    if m.entry == u32::MAX
        || off
        || vm.frames.len() + 1 >= DEPTH_LIMIT
        || vm.native_depth >= NESTING_LIMIT
        || (m.single
            && unsafe { peek32(m.env + 4) } != callback.raw()
            && !vm.gale_bind(f, callback))
    {
        return None;
    }
    if !m.strict && !m.arrow {
        if this.is_undefined() || this.is_null() {
            this = Value::from_object(vm.global_object?);
        } else if !this.is_object() {
            return None;
        }
    }
    let elements = header.elements;
    let len = match elements.and_then(|e| vm.heap.elements.get(e)) {
        None | Some(ElementsKind::Empty) => 0,
        Some(ElementsKind::PackedI32(list)) => list.len(),
        Some(ElementsKind::PackedF64(list)) => list.len(),
        Some(ElementsKind::PackedValues(list)) => list.len(),
        Some(ElementsKind::InlineI32 { len, .. }) => usize::from(*len),
        Some(ElementsKind::InlineValue(_)) => 1,
        Some(ElementsKind::Sparse(_)) => return None,
    };
    if kind < 2 && !plain_species_of(vm, array) {
        return None;
    }
    if len == 0 {
        if kind == 6 {
            return if argc >= 2 {
                Some(vm.regs[at + 3].to_bits())
            } else {
                None
            };
        }
        return Some(match kind {
            0 | 1 => new_array(vm, Vec::new()),
            3 => Value::FALSE.to_bits(),
            4 => Value::TRUE.to_bits(),
            7 => Value::from_i32(-1).to_bits(),
            _ => Value::UNDEFINED.to_bits(),
        });
    }
    let (params, entry) = (usize::from(m.params), rt().table_base + m.entry);
    let counts = m.counts;
    let run: extern "C" fn(u32, u32, u32) -> u64 = unsafe { core::mem::transmute(entry as usize) };
    let depth = vm.frames.len();
    // The result is rooted in the register below the callback's window.
    let end = vm.register_top();
    let base = end + 1;
    let n_args = if kind == 6 { 4 } else { 3 };
    let slots = params.max(n_args) + 1;
    if base + usize::from(m.max_regs) + params.max(n_args) + 300 >= REGS_CAP {
        return None;
    }
    let (result, out_elem) = if kind == 0 {
        let arr = Value::from_bits(new_array(vm, vec![Value::EMPTY; len]));
        let elem = arr.as_object().and_then(|r| vm.heap.header(r).elements);
        (arr, elem)
    } else if kind == 1 {
        let elem = vm
            .heap
            .alloc_elements(ElementsKind::PackedValues(Vec::with_capacity(8)));
        let mut h = ObjHeader::new(ObjectKind::Array);
        h.shape = ShapeId::DENSE_ARRAY;
        h.proto = vm.intrinsics.array_proto;
        h.elements = Some(elem);
        let arr = vm.heap.alloc_object(SlabClass::Class0, h);
        (Value::from_object(arr), Some(elem))
    } else {
        (Value::UNDEFINED, None)
    };
    let mut start = 0usize;
    let mut acc = Value::UNDEFINED;
    if kind == 6 {
        if argc >= 2 {
            acc = vm.regs[at + 3];
        } else {
            let first = match elements.and_then(|e| vm.heap.elements.get(e)) {
                Some(ElementsKind::PackedValues(list)) => list
                    .iter()
                    .position(|v| !v.is_empty())
                    .map(|i| (i, list[i])),
                Some(ElementsKind::PackedI32(list)) => {
                    (!list.is_empty()).then(|| (0, Value::from_i32(list[0])))
                }
                Some(ElementsKind::PackedF64(list)) => {
                    (!list.is_empty()).then(|| (0, Value::from_number(list[0])))
                }
                Some(ElementsKind::InlineI32 { len: n, data }) => {
                    ElementsKind::inline_i32_slice(*n, data)
                        .first()
                        .map(|&v| (0, Value::from_i32(v)))
                }
                Some(ElementsKind::InlineValue(v)) => (!v.is_empty()).then_some((0, *v)),
                _ => None,
            };
            let (k, v) = first?;
            acc = v;
            start = k + 1;
        }
        if start >= len {
            return Some(acc.to_bits());
        }
    }
    let mut all_num = kind < 2;
    let mut answer = match kind {
        4 => Value::TRUE,
        3 => Value::FALSE,
        6 => acc,
        7 => Value::from_i32(-1),
        _ => result,
    };
    let _ = host;
    vm.claim_registers(base);
    vm.gale_note_regs_high(base + slots);
    vm.regs[end] = if kind == 6 { acc } else { result };
    vm.regs[base..base + slots].fill(Value::UNDEFINED);
    let mut calls = 0u32;
    for i in start..len {
        // The callback may have changed the array, even its storage.
        let value = if vm.heap.elements_of(id) == elements {
            match elements.and_then(|e| vm.heap.elements.get(e)) {
                Some(ElementsKind::PackedValues(list)) => {
                    list.get(i).copied().unwrap_or(Value::EMPTY)
                }
                Some(ElementsKind::PackedI32(list)) => {
                    list.get(i).map_or(Value::EMPTY, |&n| Value::from_i32(n))
                }
                Some(ElementsKind::PackedF64(list)) => {
                    list.get(i).map_or(Value::EMPTY, |&f| Value::from_number(f))
                }
                Some(ElementsKind::InlineI32 { len: n, data }) => {
                    ElementsKind::inline_i32_slice(*n, data)
                        .get(i)
                        .copied()
                        .map_or(Value::EMPTY, Value::from_i32)
                }
                Some(ElementsKind::InlineValue(v)) => [*v].get(i).copied().unwrap_or(Value::EMPTY),
                _ => Value::EMPTY,
            }
        } else {
            vm.heap
                .elements_of(id)
                .and_then(|e| vm.heap.elements.get(e))
                .and_then(|kind| kind.get(i as u32))
                .unwrap_or(Value::EMPTY)
        };
        if value.is_empty() && kind != 5 && kind != 7 {
            if kind == 0 {
                all_num = false;
            }
            continue;
        }
        // `find` and `findIndex` visit holes too, as undefined.
        let value = if value.is_empty() {
            Value::UNDEFINED
        } else {
            value
        };
        if kind == 6 {
            vm.regs[end] = acc;
            let win = &mut vm.regs[base..base + slots];
            win[0] = this;
            win[1] = acc;
            win[2] = value;
            if counts || params > 2 {
                win[3] = Value::from_i32(i as i32);
                win[4] = array;
                if params > 4 {
                    win[5..].fill(Value::UNDEFINED);
                }
            }
        } else {
            let win = &mut vm.regs[base..base + slots];
            win[0] = this;
            win[1] = value;
            if counts || params > 1 {
                win[2] = Value::from_i32(i as i32);
                if counts || params > 2 {
                    win[3] = array;
                    if params > 3 {
                        win[4..].fill(Value::UNDEFINED);
                    }
                }
            }
        }
        if counts {
            unsafe { poke32(area() + AREA_ARGC, n_args as u32) };
        }
        calls += 1;
        let bits = run(base as u32, depth as u32, callback.raw());
        if bits == SENTINEL {
            {
                let r = rt();
                r.fns[f as usize].entered += calls;
                r.entered += calls;
            }
            give_back(&mut vm.frames, end);
            return Some(SENTINEL);
        }
        let got = Value::from_bits(bits);
        let yes = got == Value::TRUE
            || (got != Value::FALSE
                && kind > 0
                && kind != 2
                && kind != 6
                && vm::to_boolean(vm, got));
        match kind {
            0 | 1 if kind == 0 || yes => {
                let mut slot = out_elem.and_then(|e| vm.heap.elements.get_mut(e));
                match slot.as_deref_mut() {
                    Some(ElementsKind::PackedValues(out)) if kind == 0 => {
                        out[i] = got;
                        all_num &= got.is_number();
                    }
                    Some(ElementsKind::PackedValues(out)) => {
                        out.push(value);
                        all_num &= value.is_number();
                    }
                    _ => {}
                }
            }
            3 if yes => {
                answer = Value::TRUE;
                break;
            }
            4 if !yes => {
                answer = Value::FALSE;
                break;
            }
            5 if yes => {
                answer = value;
                break;
            }
            7 if yes => {
                answer = Value::from_u32(i as u32);
                break;
            }
            6 => {
                acc = got;
                vm.regs[end] = acc;
                answer = acc;
            }
            _ => {}
        }
    }
    {
        let r = rt();
        r.fns[f as usize].entered += calls;
        r.entered += calls;
    }
    if kind < 2
        && let Some(e) = out_elem
        && let Some(mut slot) = vm.heap.elements.get_mut(e)
        && let ElementsKind::PackedValues(out) = &*slot
        && (out.is_empty() || all_num)
    {
        let packed = if out.is_empty() {
            ElementsKind::Empty
        } else {
            crate::builtins::array_ops::kind_from_values(out)
        };
        if !matches!(packed, ElementsKind::PackedValues(_)) {
            *slot = packed;
        }
    }
    give_back(&mut vm.frames, end);
    Some(answer.to_bits())
}
/// Reverse array callback methods (`findLast`, `findLastIndex`, `reduceRight`) kept out of `each`.
#[inline(never)]
fn each_rev(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    at: usize,
    argc: usize,
    kind: u32,
) -> Option<u64> {
    let array = vm.regs[at + 1];
    let id = array.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY || argc == 0 {
        return None;
    }
    let callback = vm.regs[at + 2].as_object()?;
    let is_reduce = kind == 10;
    let mut this = if argc > 1 && !is_reduce {
        vm.regs[at + 3]
    } else {
        Value::UNDEFINED
    };
    let (k, _) = vm.heap.kind_payload_of(callback);
    if k != ObjectKind::Closure || vm.heap.header(callback).flags & crate::heap::FLAG_CTOR != 0 {
        return None;
    }
    let chunk = crate::vm::upvalue::closure_chunk_of_id(vm, callback)?;
    let f = vm.gale_fn_of(chunk);
    if f < 2 {
        return None;
    }
    let f = f - 2;
    let (m, off) = (&rt().meta.fns[f as usize], rt().fns[f as usize].off);
    if is_reduce && m.counts && usize::from(m.most) < 4 {
        return None;
    }
    if m.entry == u32::MAX
        || off
        || vm.frames.len() + 1 >= DEPTH_LIMIT
        || vm.native_depth >= NESTING_LIMIT
        || (m.single
            && unsafe { peek32(m.env + 4) } != callback.raw()
            && !vm.gale_bind(f, callback))
    {
        return None;
    }
    if !m.strict && !m.arrow {
        if this.is_undefined() || this.is_null() {
            this = Value::from_object(vm.global_object?);
        } else if !this.is_object() {
            return None;
        }
    }
    let elements = header.elements;
    let len = match elements.and_then(|e| vm.heap.elements.get(e)) {
        None | Some(ElementsKind::Empty) => 0,
        Some(ElementsKind::PackedI32(list)) => list.len(),
        Some(ElementsKind::PackedF64(list)) => list.len(),
        Some(ElementsKind::PackedValues(list)) => list.len(),
        Some(ElementsKind::InlineI32 { len, .. }) => usize::from(*len),
        Some(ElementsKind::InlineValue(_)) => 1,
        Some(ElementsKind::Sparse(_)) => return None,
    };
    if len == 0 {
        if is_reduce {
            return if argc >= 2 {
                Some(vm.regs[at + 3].to_bits())
            } else {
                None
            };
        }
        return Some(if kind == 9 {
            Value::from_i32(-1).to_bits()
        } else {
            Value::UNDEFINED.to_bits()
        });
    }
    let (params, entry) = (usize::from(m.params), rt().table_base + m.entry);
    let counts = m.counts;
    let run: extern "C" fn(u32, u32, u32) -> u64 = unsafe { core::mem::transmute(entry as usize) };
    let depth = vm.frames.len();
    let end = vm.register_top();
    let base = end + 1;
    let n_args = if is_reduce { 4 } else { 3 };
    let slots = params.max(n_args) + 1;
    if base + usize::from(m.max_regs) + params.max(n_args) + 300 >= REGS_CAP {
        return None;
    }
    let mut rev_len = len;
    let mut acc = Value::UNDEFINED;
    if is_reduce {
        if argc >= 2 {
            acc = vm.regs[at + 3];
        } else {
            let first = match elements.and_then(|e| vm.heap.elements.get(e)) {
                Some(ElementsKind::PackedValues(list)) => list
                    .iter()
                    .rposition(|v| !v.is_empty())
                    .map(|i| (i, list[i])),
                Some(ElementsKind::PackedI32(list)) => (!list.is_empty())
                    .then(|| (list.len() - 1, Value::from_i32(list[list.len() - 1]))),
                Some(ElementsKind::PackedF64(list)) => (!list.is_empty())
                    .then(|| (list.len() - 1, Value::from_number(list[list.len() - 1]))),
                Some(ElementsKind::InlineI32 { len: n, data }) => {
                    let slice = ElementsKind::inline_i32_slice(*n, data);
                    slice.last().map(|&v| (slice.len() - 1, Value::from_i32(v)))
                }
                Some(ElementsKind::InlineValue(v)) => (!v.is_empty()).then_some((0, *v)),
                _ => None,
            };
            let (k, v) = first?;
            acc = v;
            rev_len = k;
        }
        if rev_len == 0 {
            return Some(acc.to_bits());
        }
    }
    let mut answer = match kind {
        10 => acc,
        9 => Value::from_i32(-1),
        _ => Value::UNDEFINED,
    };
    let _ = host;
    vm.claim_registers(base);
    vm.gale_note_regs_high(base + slots);
    vm.regs[end] = acc;
    vm.regs[base..base + slots].fill(Value::UNDEFINED);
    let mut calls = 0u32;
    for i in (0..rev_len).rev() {
        let value = if vm.heap.elements_of(id) == elements {
            match elements.and_then(|e| vm.heap.elements.get(e)) {
                Some(ElementsKind::PackedValues(list)) => {
                    list.get(i).copied().unwrap_or(Value::EMPTY)
                }
                Some(ElementsKind::PackedI32(list)) => {
                    list.get(i).map_or(Value::EMPTY, |&n| Value::from_i32(n))
                }
                Some(ElementsKind::PackedF64(list)) => {
                    list.get(i).map_or(Value::EMPTY, |&f| Value::from_number(f))
                }
                Some(ElementsKind::InlineI32 { len: n, data }) => {
                    ElementsKind::inline_i32_slice(*n, data)
                        .get(i)
                        .copied()
                        .map_or(Value::EMPTY, Value::from_i32)
                }
                Some(ElementsKind::InlineValue(v)) => [*v].get(i).copied().unwrap_or(Value::EMPTY),
                _ => Value::EMPTY,
            }
        } else {
            vm.heap
                .elements_of(id)
                .and_then(|e| vm.heap.elements.get(e))
                .and_then(|kind| kind.get(i as u32))
                .unwrap_or(Value::EMPTY)
        };
        if value.is_empty() && is_reduce {
            continue;
        }
        let value = if value.is_empty() {
            Value::UNDEFINED
        } else {
            value
        };
        if is_reduce {
            vm.regs[end] = acc;
            let win = &mut vm.regs[base..base + slots];
            win[0] = this;
            win[1] = acc;
            win[2] = value;
            if counts || params > 2 {
                win[3] = Value::from_i32(i as i32);
                win[4] = array;
                if params > 4 {
                    win[5..].fill(Value::UNDEFINED);
                }
            }
        } else {
            let win = &mut vm.regs[base..base + slots];
            win[0] = this;
            win[1] = value;
            if counts || params > 1 {
                win[2] = Value::from_i32(i as i32);
                if counts || params > 2 {
                    win[3] = array;
                    if params > 3 {
                        win[4..].fill(Value::UNDEFINED);
                    }
                }
            }
        }
        if counts {
            unsafe { poke32(area() + AREA_ARGC, n_args as u32) };
        }
        calls += 1;
        let bits = run(base as u32, depth as u32, callback.raw());
        if bits == SENTINEL {
            {
                let r = rt();
                r.fns[f as usize].entered += calls;
                r.entered += calls;
            }
            give_back(&mut vm.frames, end);
            return Some(SENTINEL);
        }
        let got = Value::from_bits(bits);
        if is_reduce {
            acc = got;
            vm.regs[end] = acc;
            answer = acc;
        } else if got == Value::TRUE || (got != Value::FALSE && vm::to_boolean(vm, got)) {
            answer = if kind == 9 {
                Value::from_u32(i as u32)
            } else {
                value
            };
            break;
        }
    }
    {
        let r = rt();
        r.fns[f as usize].entered += calls;
        r.entered += calls;
    }
    give_back(&mut vm.frames, end);
    Some(answer.to_bits())
}
/// Ends what `claim_registers` did for the top frame.
fn give_back(frames: &mut [CallFrame], end: usize) {
    if let Some(frame) = frames.last_mut() {
        frame.set_reg_end(end as u32);
    }
}
/// A dense array's elements, or `None` when they are sparse or too large to copy here.
enum Dense<'a> {
    Empty,
    I32(&'a [i32]),
    F64(&'a [f64]),
    Values(&'a [Value]),
}
impl Dense<'_> {
    fn count(&self) -> usize {
        match self {
            Dense::Empty => 0,
            Dense::I32(list) => list.len(),
            Dense::F64(list) => list.len(),
            Dense::Values(list) => list.len(),
        }
    }
}
fn dense<'a>(elements: Option<&'a ElementsKind>) -> Option<Dense<'a>> {
    let limit = crate::builtins::MAX_DENSE_ARRAY_LEN as usize;
    match elements {
        None | Some(ElementsKind::Empty) => Some(Dense::Empty),
        Some(ElementsKind::PackedI32(list)) if list.len() <= limit => Some(Dense::I32(list)),
        Some(ElementsKind::InlineI32 { len, data }) => {
            Some(Dense::I32(ElementsKind::inline_i32_slice(*len, data)))
        }
        Some(ElementsKind::PackedF64(list)) if list.len() <= limit => Some(Dense::F64(list)),
        Some(ElementsKind::PackedValues(list)) if list.len() <= limit => Some(Dense::Values(list)),
        Some(ElementsKind::InlineValue(v)) => Some(Dense::Values(core::slice::from_ref(v))),
        _ => None,
    }
}
/// Allocates a dense array with `kind` as its elements.
fn new_array_kind(vm: &mut Vm, kind: ElementsKind) -> u64 {
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = vm.intrinsics.array_proto;
    header.elements = match kind {
        ElementsKind::Empty => None,
        kind => Some(vm.heap.alloc_elements(kind)),
    };
    let array = vm.heap.alloc_object(SlabClass::Class0, header);
    Value::from_object(array).to_bits()
}
/// `a.concat(b)` for an ordinary dense array, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_concat_arrays(a: u64, b: u64) -> u64 {
    let vm = vm();
    let (av, bv) = (Value::from_bits(a), Value::from_bits(b));
    let Some(aid) = av.as_object() else {
        return SENTINEL;
    };
    let aheader = vm.heap.header(aid);
    if aheader.kind != ObjectKind::Array
        || aheader.shape != ShapeId::DENSE_ARRAY
        || aheader.proto != vm.intrinsics.array_proto
    {
        return SENTINEL;
    }
    let clean = concat_proto_clean(vm);
    if !clean && vm::peek_property(vm, av, SPREADABLE).is_some() {
        return SENTINEL;
    }
    let mut spread = None;
    if let Some(bid) = bv.as_object() {
        let bheader = vm.heap.header(bid);
        // An argument that is no array is one more element, unless it says otherwise.
        if bheader.kind == ObjectKind::Ordinary
            && !vm::needs_engine(vm, bv, SPREADABLE, false)
            && vm::peek_property(vm, bv, SPREADABLE).is_none()
        {
            // b is one element.
        } else if bheader.kind == ObjectKind::Array
            && bheader.shape == ShapeId::DENSE_ARRAY
            && bheader.proto == vm.intrinsics.array_proto
            && (clean || vm::peek_property(vm, bv, SPREADABLE).is_none())
        {
            spread = Some(bheader.elements);
        } else {
            return SENTINEL;
        }
    }
    if !clean && !plain_species_of(vm, av) {
        return SENTINEL;
    }
    let kind = {
        let a_kind = dense(aheader.elements.and_then(|e| vm.heap.elements.get(e)));
        let Some(a_kind) = a_kind else {
            return SENTINEL;
        };
        let limit = crate::builtins::MAX_DENSE_ARRAY_LEN as usize;
        if let Some(elements) = spread {
            let b_kind = dense(elements.and_then(|e| vm.heap.elements.get(e)));
            let Some(b_kind) = b_kind else {
                return SENTINEL;
            };
            if a_kind.count() + b_kind.count() > limit {
                return SENTINEL;
            }
            match (a_kind, b_kind) {
                (Dense::Empty, Dense::Empty) => ElementsKind::Empty,
                (Dense::Empty, Dense::I32(list)) => ElementsKind::PackedI32(list.to_vec()),
                (Dense::Empty, Dense::F64(list)) => ElementsKind::PackedF64(list.to_vec()),
                (Dense::Empty, Dense::Values(list)) => ElementsKind::PackedValues(list.to_vec()),
                (Dense::I32(list), Dense::Empty) => ElementsKind::PackedI32(list.to_vec()),
                (Dense::F64(list), Dense::Empty) => ElementsKind::PackedF64(list.to_vec()),
                (Dense::Values(list), Dense::Empty) => ElementsKind::PackedValues(list.to_vec()),
                (Dense::I32(x), Dense::I32(y)) => {
                    let mut out = Vec::with_capacity(x.len() + y.len());
                    out.extend_from_slice(x);
                    out.extend_from_slice(y);
                    ElementsKind::PackedI32(out)
                }
                (Dense::F64(x), Dense::F64(y)) => {
                    let mut out = Vec::with_capacity(x.len() + y.len());
                    out.extend_from_slice(x);
                    out.extend_from_slice(y);
                    ElementsKind::PackedF64(out)
                }
                (Dense::Values(x), Dense::Values(y)) => {
                    let mut out = Vec::with_capacity(x.len() + y.len());
                    out.extend_from_slice(x);
                    out.extend_from_slice(y);
                    ElementsKind::PackedValues(out)
                }
                _ => return SENTINEL,
            }
        } else {
            if a_kind.count() + 1 > limit {
                return SENTINEL;
            }
            match a_kind {
                Dense::Empty => ElementsKind::PackedValues(vec![bv]),
                Dense::Values(list) => {
                    let mut out = Vec::with_capacity(list.len() + 1);
                    out.extend_from_slice(list);
                    out.push(bv);
                    ElementsKind::PackedValues(out)
                }
                Dense::I32(list) => {
                    let Some(n) = bv.as_i32() else {
                        return SENTINEL;
                    };
                    let mut out = Vec::with_capacity(list.len() + 1);
                    out.extend_from_slice(list);
                    out.push(n);
                    ElementsKind::PackedI32(out)
                }
                Dense::F64(list) => {
                    let Some(n) = bv.as_f64() else {
                        return SENTINEL;
                    };
                    let mut out = Vec::with_capacity(list.len() + 1);
                    out.extend_from_slice(list);
                    out.push(n);
                    ElementsKind::PackedF64(out)
                }
            }
        }
    };
    new_array_kind(vm, kind)
}
/// Cached answer for the `Array.prototype` chain that `concat` and species checks inspect.
#[derive(Clone, Copy)]
struct ConcatProtoCache {
    token: usize,
    epoch: u64,
    proto: u32,
    atom: Atom,
    array_bits: u64,
    clean: bool,
}
const EMPTY_CONCAT_PROTO: ConcatProtoCache = ConcatProtoCache {
    token: 0,
    epoch: 0,
    proto: 0,
    atom: Atom::INVALID,
    array_bits: 0,
    clean: false,
};
static mut CONCAT_PROTO_CACHE: ConcatProtoCache = EMPTY_CONCAT_PROTO;
#[inline(always)]
#[allow(static_mut_refs)]
fn concat_proto_cache() -> &'static mut ConcatProtoCache {
    unsafe { &mut CONCAT_PROTO_CACHE }
}
/// Forgets the cached answer when a new module links.
pub(super) fn clear_concat_cache() {
    *concat_proto_cache() = EMPTY_CONCAT_PROTO;
}
/// Whether `Array.prototype`'s chain is stock: no spreadable symbol and the global constructor.
fn concat_proto_clean(vm: &mut Vm) -> bool {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return false;
    };
    let proto = array_proto.raw();
    let token = rt().calls.as_ptr() as usize;
    let epoch = vm.heap.shapes.global_proto_epoch();
    let cache = concat_proto_cache();
    if cache.token == token && cache.proto == proto && cache.epoch == epoch {
        if !cache.clean {
            return false;
        }
        let atom = cache.atom;
        if atom != Atom::INVALID
            && vm
                .global_binding(atom)
                .is_some_and(|binding| binding.value.to_bits() == cache.array_bits)
        {
            return true;
        }
    }
    let stock = stock_concat_proto(vm, array_proto);
    let cache = concat_proto_cache();
    cache.token = token;
    cache.proto = proto;
    cache.epoch = vm.heap.shapes.global_proto_epoch();
    cache.clean = stock.is_some();
    if let Some((atom, value)) = stock {
        cache.atom = atom;
        cache.array_bits = value.to_bits();
    }
    stock.is_some()
}
/// Checks the `Array.prototype` chain once per prototype epoch.
fn stock_concat_proto(vm: &mut Vm, array_proto: ObjectId) -> Option<(Atom, Value)> {
    vm::watch_chain(vm, array_proto);
    let atom = vm.atoms.find_bytes(b"Array")?;
    let value = vm.global_binding(atom)?.value;
    let mut ctor_ok = false;
    let mut at = Some(array_proto);
    while let Some(id) = at {
        let h = vm.heap.header(id);
        if matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy) || h.shape == ShapeId::PROXY {
            return None;
        }
        if crate::vm::property::own_private(vm, id, SPREADABLE).is_some() {
            return None;
        }
        if id == array_proto
            && let Some((flags, ctor, _)) =
                crate::vm::property::own_private(vm, id, Atom::CONSTRUCTOR)
        {
            ctor_ok = !flags.is_accessor() && ctor == value;
        }
        at = h.proto;
    }
    ctor_ok.then_some((atom, value))
}
/// `plain_species` without interning its two names on every call.
fn plain_species_of(vm: &Vm, array: Value) -> bool {
    let Some(name) = vm.atoms.find_bytes(b"Array") else {
        return false;
    };
    let global = vm.global_binding(name).map(|binding| binding.value);
    global.is_some() && vm::peek_property(vm, array, Atom::CONSTRUCTOR) == global
}
/// The character at an index of a string, or `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_char_at(text: u64, index: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(text).as_string() else {
        return SENTINEL;
    };
    if index < 0 || index as u32 >= vm.heap.strings.len(id) {
        return SENTINEL;
    }
    if let Some(&b) = vm
        .heap
        .strings
        .as_latin1(id)
        .and_then(|s| s.get(index as usize))
    {
        return Value::from_string(vm.heap.strings.intern_latin1(&[b])).to_bits();
    }
    let one = vm.heap.strings.slice(id, index as u32, 1);
    Value::from_string(one).to_bits()
}
/// Whether an object has a property, own or inherited, or `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_fill_in(at: u32, n: u32, id: u32, key: u64) -> u64 {
    let vm = vm();
    let (Some(o), Some(key)) = (ObjectId::from_raw(id), Value::from_bits(key).as_string()) else {
        return SENTINEL;
    };
    let answer = h_in(
        Value::from_string(key).to_bits(),
        Value::from_object(o).to_bits(),
    );
    if answer < 0 || vm.heap.shape_of(o) == ShapeId::DICT {
        return SENTINEL;
    }
    if let Some(proto) = vm.heap.proto_of(o) {
        vm::watch_chain(vm, proto);
    }
    let answer = if answer != 0 {
        Value::TRUE
    } else {
        Value::FALSE
    }
    .to_bits();
    fill_place(at, n, vm.heap.get_word(id, 0), answer);
    answer
}
/// Resolves a property key to an atom without flattening a short Latin-1 rope.
fn key_atom_no_flatten(vm: &mut Vm, key: StringId) -> Atom {
    if let Some(atom) = vm.heap.strings.key_atom(key) {
        return atom;
    }
    let len = vm.heap.strings.len(key) as usize;
    if len <= 64 && vm.heap.strings.is_ascii(key) {
        let mut buf = [0u8; 64];
        if vm.heap.strings.copy_ascii(key, &mut buf[..len]).is_some() {
            let text = &buf[..len];
            let mut atom = vm.atoms.find_bytes(text);
            if atom.is_none()
                && let Ok(s) = core::str::from_utf8(text)
            {
                atom = Some(vm.atoms.intern(s));
            }
            if let Some(atom) = atom {
                vm.heap.strings.remember_key(key, atom);
                return atom;
            }
        }
    }
    string_to_atom(vm, key)
}
/// Whether adding `atom` to `id` defines a plain data property, caching the prototype check.
fn cached_plain_add(vm: &mut Vm, id: ObjectId, proto: Option<ObjectId>, atom: Atom) -> bool {
    let Some(proto) = proto else {
        return true;
    };
    let proto_raw = proto.raw();
    let epoch = vm.heap.shapes.global_proto_epoch();
    let slot = ((proto_raw ^ atom.0.wrapping_mul(0x9E37)) & 1023) as usize;
    if rt().adds[slot] == (proto_raw, atom.0, epoch) {
        return true;
    }
    if !vm::plain_add(vm, id, atom) {
        return false;
    }
    rt().adds[slot] = (proto_raw, atom.0, vm.heap.shapes.global_proto_epoch());
    true
}
/// Converts `id` to dictionary storage and adds a new property to it.
fn dict_add(vm: &mut Vm, id: ObjectId, atom: Atom, value: u64) -> i32 {
    if crate::vm::property_cold::convert_to_dict(vm, id).is_err() {
        return 0;
    }
    let aux = vm.heap.header(id).aux;
    let Some(mut dict) = vm.heap.dicts.get_raw_mut(aux) else {
        return 0;
    };
    dict.insert(
        atom,
        PropertyFlags::DEFAULT,
        Value::from_bits(value),
        Value::UNDEFINED,
    );
    1
}
/// Adds a new property to an object whose shape is already `DICT`.
fn dict_insert_new(vm: &mut Vm, id: ObjectId, atom: Atom, value: u64) -> i32 {
    let header = vm.heap.header(id);
    let fast_add = match header.proto {
        None => true,
        Some(proto) => {
            let proto_raw = proto.raw();
            let slot = ((proto_raw ^ atom.0.wrapping_mul(0x9E37)) & 1023) as usize;
            rt().adds[slot] == (proto_raw, atom.0, vm.heap.shapes.global_proto_epoch())
        }
    };
    if !fast_add && !cached_plain_add(vm, id, header.proto, atom) {
        return 0;
    }
    let aux = vm.heap.header(id).aux;
    let Some(mut dict) = vm.heap.dicts.get_raw_mut(aux) else {
        return 0;
    };
    dict.insert(
        atom,
        PropertyFlags::DEFAULT,
        Value::from_bits(value),
        Value::UNDEFINED,
    );
    1
}
/// `obj[key] = value` for a string key on a plain object or dense array, when that adds or
/// overwrites a plain data property.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_named(obj: u64, key: u64, value: u64) -> i32 {
    let vm = vm();
    rt().helper_calls[12] += 1;
    let (Some(id), Some(key)) = (
        Value::from_bits(obj).as_object(),
        Value::from_bits(key).as_string(),
    ) else {
        return 0;
    };
    let header = vm.heap.header(id);
    if rt().trace.is_some() && header.flags & FLAG_IS_PROTO != 0 {
        let names = vm
            .heap
            .dicts
            .get_raw(header.aux)
            .map(|d| {
                d.iter()
                    .take(12)
                    .map(|e| vm.atoms.resolve(e.atom).unwrap_or("?").to_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        trace(format!("write to prototype {names}").leak());
    }
    let blocked = FLAG_EXTENSIBLE | FLAG_IS_PROTO | 0b110 | crate::heap::FLAG_SHARED_ELEMENTS;
    let plain_flags =
        header.flags & blocked == FLAG_EXTENSIBLE && header.flags & crate::heap::FLAG_EXOTIC == 0;
    if header.kind == ObjectKind::Array {
        if header.shape != ShapeId::DENSE_ARRAY || !plain_flags {
            return 0;
        }
        return key_index(vm, key).map_or(0, |index| set_named_element(vm, id, key, index, value));
    }
    if header.kind != ObjectKind::Ordinary || header.shape == ShapeId::PROXY || !plain_flags {
        return 0;
    }
    let shape = header.shape.0;
    let known = u64::from(shape) << 32 | u64::from(key.0);
    let at = ((shape.wrapping_mul(0x9E37_79B1) >> 8 ^ key.0.wrapping_mul(0x85EB_CA6B) >> 12) & 1023)
        as usize;
    let gc = vm.heap.gc_count() as u32;
    if header.elements.is_none() && header.shape != ShapeId::DICT {
        let e = set_named_cache()[at];
        if e.known == known && e.gc == gc {
            let slot = e.slot;
            let value = Value::from_bits(value);
            if slot < u32::from(header.inline_cap) {
                vm.heap.set_inline_value(id, slot as u8, value);
                return 1;
            }
            let index = slot - u32::from(header.inline_cap);
            if index < vm.heap.outside_room(id) as u32 {
                vm.heap.set_outside_value(id, index, value);
                return 1;
            }
            return i32::from(vm::write_own_slot(vm, id, slot as u16, value).is_ok());
        }
        let t = set_trans_cache()[at];
        if t.known == known
            && t.gc == gc
            && t.proto == header.proto.map_or(0, ObjectId::raw)
            && t.epoch == vm.heap.shapes.global_proto_epoch()
        {
            let next = ShapeId(t.next_shape);
            let slot = t.slot as u16;
            vm.heap.set_shape(id, next);
            let value = Value::from_bits(value);
            if slot < u16::from(header.inline_cap) {
                vm.heap.set_inline_value(id, slot as u8, value);
            } else {
                let index = u32::from(slot - u16::from(header.inline_cap));
                if index < vm.heap.outside_room(id) as u32 {
                    vm.heap.set_outside_value(id, index, value);
                } else {
                    let _ = vm::write_own_slot(vm, id, slot, value);
                }
            }
            return 1;
        }
    }
    if header.elements.is_some()
        && let Some(index) = key_index(vm, key)
    {
        return set_named_element(vm, id, key, index, value);
    }
    let atom = key_atom_no_flatten(vm, key);
    if rt().trace.is_some() && !vm::plain_add(vm, id, atom) {
        let names = vm
            .heap
            .shapes
            .shape(header.shape)
            .map_or(0, |s| s.prop_count());
        trace(
            format!(
                "write refused {} {names} own {}",
                vm.atoms.resolve(atom).unwrap_or("?"),
                vm::has_own_plain(vm, id, atom)
            )
            .leak(),
        );
    }
    if header.shape == ShapeId::DICT {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) else {
            return 0;
        };
        if let Some(e) = dict.get_mut(atom) {
            if e.flags.is_accessor() || !e.flags.is_writable() {
                return 0;
            }
            e.value = Value::from_bits(value);
            return 1;
        }
        drop(dict);
        return match classify_new_name(vm, header.proto, atom) {
            NewName::Bad => 0,
            NewName::Index(index) => set_named_element(vm, id, key, index, value),
            NewName::Normal => dict_insert_new(vm, id, atom, value),
        };
    }
    if header.shape != ShapeId::EMPTY && !header.shape.is_dynamic() {
        return 0;
    }
    if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        if slot.flags.is_accessor() || !slot.flags.is_writable() {
            return 0;
        }
        if header.shape.is_dynamic() {
            let offset = u32::from(slot.offset);
            set_named_cache()[at] = NamedEntry {
                known,
                slot: offset,
                gc,
            };
            named_cache()[at] = NamedEntry {
                known,
                slot: offset,
                gc,
            };
        }
        let value = Value::from_bits(value);
        if slot.offset < u16::from(header.inline_cap) {
            vm.heap.set_inline_value(id, slot.offset as u8, value);
            return 1;
        }
        let index = u32::from(slot.offset - u16::from(header.inline_cap));
        if index < vm.heap.outside_room(id) as u32 {
            vm.heap.set_outside_value(id, index, value);
            return 1;
        }
        return i32::from(vm::write_own_slot(vm, id, slot.offset, value).is_ok());
    }
    match classify_new_name(vm, header.proto, atom) {
        NewName::Bad => return 0,
        NewName::Index(index) => return set_named_element(vm, id, key, index, value),
        NewName::Normal => {}
    }
    if !cached_plain_add(vm, id, header.proto, atom) {
        return 0;
    }
    let big = vm
        .heap
        .shapes
        .shape(header.shape)
        .is_some_and(|s| s.prop_count() > 60);
    if big && !vm.heap.shapes.expects_computed(header.shape, atom) {
        return dict_add(vm, id, atom, value);
    }
    let next = vm
        .heap
        .shapes
        .transition(header.shape, atom, PropertyFlags::DEFAULT);
    if !next.is_dynamic() {
        return dict_add(vm, id, atom, value);
    }
    h_push_slot(id.raw(), next.0, value);
    let gc = vm.heap.gc_count() as u32;
    let slot = vm
        .heap
        .shapes
        .shape(next)
        .map_or(0, |s| s.last_slot().offset);
    let next_known = u64::from(next.0) << 32 | u64::from(key.0);
    let next_at = ((next.0.wrapping_mul(0x9E37_79B1) >> 8 ^ key.0.wrapping_mul(0x85EB_CA6B) >> 12)
        & 1023) as usize;
    named_cache()[next_at] = NamedEntry {
        known: next_known,
        slot: u32::from(slot),
        gc,
    };
    if header.shape == ShapeId::EMPTY || header.shape.is_dynamic() {
        let proto_raw = header.proto.map_or(0, ObjectId::raw);
        set_trans_cache()[at] = SetTransEntry {
            known,
            next_shape: next.0,
            slot: u32::from(slot),
            proto: proto_raw,
            gc,
            epoch: vm.heap.shapes.global_proto_epoch(),
        };
    }
    1
}
/// Parses an ASCII array index from a string key without flattening it.
fn key_index(vm: &Vm, key: StringId) -> Option<u32> {
    let strings = &vm.heap.strings;
    let len = strings.len(key);
    if len == 0 || len > 10 || !strings.is_ascii(key) {
        return None;
    }
    strings.with_key_text(key, parse_index)
}
/// Reads `text` as an array index: digits with no leading zero, below `u32::MAX`.
fn parse_index(text: &[u8]) -> Option<u32> {
    let (&first, rest) = text.split_first()?;
    if first == b'0' && !rest.is_empty() {
        return None;
    }
    let index = text.iter().try_fold(0u32, |index, &byte| {
        let digit = byte.checked_sub(b'0').filter(|&d| d <= 9)?;
        index.checked_mul(10)?.checked_add(u32::from(digit))
    })?;
    (index != u32::MAX).then_some(index)
}
/// Classifies a newly added string property name on a plain object.
enum NewName {
    Normal,
    Index(u32),
    Bad,
}
/// Checks whether `atom` is an array index, a forbidden `__proto__`, or a normal own name.
#[inline]
fn classify_new_name(vm: &Vm, proto: Option<ObjectId>, atom: Atom) -> NewName {
    let Some(name) = vm.atoms.resolve(atom) else {
        return NewName::Bad;
    };
    let bytes = name.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_digit)
        && let Some(index) = parse_index(bytes)
    {
        return NewName::Index(index);
    }
    if name == "__proto__" && proto.is_some() {
        return NewName::Bad;
    }
    NewName::Normal
}
/// Writes `obj["index"] = value` on a plain object or dense array as an element, never a dictionary
/// entry.
#[inline(never)]
fn set_named_element(vm: &mut Vm, id: ObjectId, key: StringId, index: u32, value: u64) -> i32 {
    let header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_SHARED_ELEMENTS != 0 {
        return 0;
    }
    let value = Value::from_bits(value);
    if let Some(elements) = header.elements
        && let Some(current) = vm.heap.elements.get_elem(elements, index)
        && !current.is_empty()
    {
        return i32::from(vm.heap.elements.set_elem(elements, index, value));
    }
    let atom = key_atom_no_flatten(vm, key);
    if let Some(written) = set_own_named_index(vm, id, header, atom, value) {
        return written;
    }
    if !crate::vm::ic::inherits_no_index_at(vm, header.proto, index) {
        return 0;
    }
    crate::vm::property::store_element(vm, id, index, value);
    1
}
/// Overwrites an own named property that stands for an array index, if one exists.
fn set_own_named_index(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
    value: Value,
) -> Option<i32> {
    if header.shape == ShapeId::DICT {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) else {
            return Some(0);
        };
        let entry = dict.get_mut(atom)?;
        if entry.flags.is_accessor() || !entry.flags.is_writable() {
            return Some(0);
        }
        entry.value = value;
        return Some(1);
    }
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    if slot.flags.is_accessor() || !slot.flags.is_writable() {
        return Some(0);
    }
    let stored = if slot.offset < u16::from(header.inline_cap) {
        vm.heap.set_inline_value(id, slot.offset as u8, value);
        true
    } else {
        let index = u32::from(slot.offset - u16::from(header.inline_cap));
        if index < vm.heap.outside_room(id) as u32 {
            vm.heap.set_outside_value(id, index, value);
            true
        } else {
            vm::write_own_slot(vm, id, slot.offset, value).is_ok()
        }
    };
    Some(i32::from(stored))
}
/// Cache slot in the named caches for a dynamic shape and string or symbol key id.
#[inline]
fn named_cache_slot(shape: u32, sid: u32) -> usize {
    let hi = shape.wrapping_mul(0x9E37_79B1) >> 8;
    let lo = sid.wrapping_mul(0x85EB_CA6B) >> 12;
    ((hi ^ lo) & 1023) as usize
}
/// `obj[symbol] = value` on a plain object, delegating string keys to `h_set_named`.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_symbol(obj: u64, key: u64, value: u64) -> i32 {
    let key_val = Value::from_bits(key);
    let Some(sym) = key_val.as_symbol() else {
        return if key_val.is_string() {
            h_set_named(obj, key, value)
        } else {
            0
        };
    };
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return 0;
    };
    set_symbol_named(vm, id, sym, value)
}
/// `obj[symbol] = value` on a plain object, when that adds or overwrites a plain data property.
#[inline(never)]
fn set_symbol_named(vm: &mut Vm, id: ObjectId, sym: crate::value::SymbolId, value: u64) -> i32 {
    let atom = Atom::from_symbol(sym);
    if crate::vm::is_private_atom(atom) {
        return 0;
    }
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.elements.is_some()
        || header.flags & (FLAG_EXTENSIBLE | FLAG_IS_PROTO | 0b110) != FLAG_EXTENSIBLE
    {
        return 0;
    }
    if header.shape == ShapeId::DICT {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) else {
            return 0;
        };
        if let Some(e) = dict.get_mut(atom) {
            if e.flags.is_accessor() || !e.flags.is_writable() {
                return 0;
            }
            e.value = Value::from_bits(value);
            return 1;
        }
        let fast_add = match header.proto {
            None => true,
            Some(proto) => {
                let proto_raw = proto.raw();
                let slot = ((proto_raw ^ atom.0.wrapping_mul(0x9E37)) & 1023) as usize;
                rt().adds[slot] == (proto_raw, atom.0, vm.heap.shapes.global_proto_epoch())
            }
        };
        if fast_add {
            dict.insert(
                atom,
                PropertyFlags::DEFAULT,
                Value::from_bits(value),
                Value::UNDEFINED,
            );
            return 1;
        }
        drop(dict);
        if !cached_plain_add(vm, id, header.proto, atom) {
            return 0;
        }
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) else {
            return 0;
        };
        dict.insert(
            atom,
            PropertyFlags::DEFAULT,
            Value::from_bits(value),
            Value::UNDEFINED,
        );
        return 1;
    }
    if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        if slot.flags.is_accessor() || !slot.flags.is_writable() {
            return 0;
        }
        if header.shape.is_dynamic() && sym.0 < 0x8000_0000 {
            let sid = sym.0 | 0x8000_0000;
            let known = u64::from(header.shape.0) << 32 | u64::from(sid);
            let gc = vm.heap.gc_count() as u32;
            set_named_cache()[named_cache_slot(header.shape.0, sid)] = NamedEntry {
                known,
                slot: u32::from(slot.offset),
                gc,
            };
        }
        let value = Value::from_bits(value);
        if slot.offset < u16::from(header.inline_cap) {
            vm.heap.set_inline_value(id, slot.offset as u8, value);
            return 1;
        }
        let index = u32::from(slot.offset - u16::from(header.inline_cap));
        if index < vm.heap.outside_room(id) as u32 {
            vm.heap.set_outside_value(id, index, value);
            return 1;
        }
        return i32::from(vm::write_own_slot(vm, id, slot.offset, value).is_ok());
    }
    if vm
        .heap
        .shapes
        .shape(header.shape)
        .is_some_and(|s| s.prop_count() > 60)
        || !cached_plain_add(vm, id, header.proto, atom)
    {
        return 0;
    }
    let next = vm
        .heap
        .shapes
        .transition(header.shape, atom, PropertyFlags::DEFAULT);
    if !next.is_dynamic() {
        return 0;
    }
    h_push_slot(id.raw(), next.0, value);
    1
}
/// `map.get(key)` on a real `Map`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_map_get(map: u64, key: u64) -> u64 {
    rt().helper_calls[13] += 1;
    match map_entry(map, key) {
        Some(v) => v.unwrap_or(Value::UNDEFINED).to_bits(),
        None => SENTINEL,
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn h_map_has(map: u64, key: u64) -> i32 {
    rt().helper_calls[13] += 1;
    map_entry(map, key).map_or(-1, |v| i32::from(v.is_some()))
}
/// `map.set(key, value)` on a real `Map`, else `0`.
#[unsafe(no_mangle)]
pub extern "C" fn h_map_set(map: u64, key: u64, value: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(map).as_object() else {
        return 0;
    };
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Map {
        return 0;
    }
    crate::builtins::collections::keyed::map_store_obj(
        vm,
        id,
        payload,
        Value::from_bits(key),
        Value::from_bits(value),
    );
    1
}
/// `map.delete(key)` on a real `Map`, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_map_delete(map: u64, key: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(map).as_object() else {
        return -1;
    };
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Map {
        return -1;
    }
    i32::from(crate::builtins::collections::keyed::map_delete(
        vm,
        payload,
        Value::from_bits(key),
    ))
}
/// `set.has(key)` on a real `Set`, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_has(set: u64, key: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(set).as_object() else {
        return -1;
    };
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Set {
        return -1;
    }
    i32::from(crate::builtins::collections::keyed::set_has(
        vm,
        payload,
        Value::from_bits(key),
    ))
}
/// `set.add(key)` on a real `Set`, else `0`.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_add(set: u64, key: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(set).as_object() else {
        return 0;
    };
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Set {
        return 0;
    }
    crate::builtins::collections::keyed::set_add_obj(vm, id, payload, Value::from_bits(key));
    1
}
/// `set.delete(key)` on a real `Set`, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_delete(set: u64, key: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(set).as_object() else {
        return -1;
    };
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Set {
        return -1;
    }
    i32::from(crate::builtins::collections::keyed::set_delete(
        vm,
        payload,
        Value::from_bits(key),
    ))
}
/// Looks up a `WeakMap` entry for an object or symbol key.
fn weakmap_entry(map: u64, key: u64) -> Option<Option<Value>> {
    let vm = vm();
    let id = Value::from_bits(map).as_object()?;
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::WeakMap {
        return None;
    }
    let k = Value::from_bits(key);
    if !k.is_object() && !k.is_symbol() {
        return Some(None);
    }
    Some(
        vm.heap
            .weak_maps
            .get_raw(payload)
            .and_then(|data| data.entries.get(&k).copied()),
    )
}
/// `weakMap.get(key)` on a real `WeakMap`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_weakmap_get(map: u64, key: u64) -> u64 {
    match weakmap_entry(map, key) {
        Some(v) => v.unwrap_or(Value::UNDEFINED).to_bits(),
        None => SENTINEL,
    }
}
/// `weakMap.has(key)` on a real `WeakMap`, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_weakmap_has(map: u64, key: u64) -> i32 {
    weakmap_entry(map, key).map_or(-1, |v| i32::from(v.is_some()))
}
/// `weakMap.set(key, value)` for an object key on a real `WeakMap`, else `0`.
#[unsafe(no_mangle)]
pub extern "C" fn h_weakmap_set(map: u64, key: u64, value: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(map).as_object() else {
        return 0;
    };
    let (kind, payload) = vm.heap.kind_payload_of(id);
    let k = Value::from_bits(key);
    if kind != ObjectKind::WeakMap || !k.is_object() {
        return 0;
    }
    crate::builtins::collections::weak::weak_map_store(vm, payload, k, Value::from_bits(value));
    1
}
/// `date.getTime()` on a real `Date`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_date_get_time(date: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(date).as_object() else {
        return SENTINEL;
    };
    if vm.heap.kind_of(id) != ObjectKind::Date {
        return SENTINEL;
    }
    let time = f64::from_bits(vm.heap.get_word(id.raw(), 2));
    Value::from_number(time).to_bits()
}
/// Maps a date getter field (`0..=15`) to its calendar extractor.
fn date_field(base: f64, field: i32) -> f64 {
    match field & 7 {
        0 => dm::year_from_time(base),
        1 => dm::month_from_time(base),
        2 => dm::date_from_time(base),
        3 => dm::week_day(base),
        4 => dm::hour_from_time(base),
        5 => dm::min_from_time(base),
        6 => dm::sec_from_time(base),
        _ => dm::ms_from_time(base),
    }
}
/// `date.get*()` or `getUTC*()` by field, or `getTimezoneOffset` (16), else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_date_get(date: u64, field: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(date).as_object() else {
        return SENTINEL;
    };
    if vm.heap.kind_of(id) != ObjectKind::Date || !(0..=16).contains(&field) {
        return SENTINEL;
    }
    let t = f64::from_bits(vm.heap.get_word(id.raw(), 2));
    if !t.is_finite() {
        return Value::from_number(f64::NAN).to_bits();
    }
    if field == 16 {
        let offset = host().local_tz_offset_ms(t);
        let value = if offset == 0 {
            Value::from_i32(0)
        } else {
            Value::from_number(-f64::from(offset) / dm::MS_PER_MINUTE)
        };
        return value.to_bits();
    }
    let base = if field < 8 {
        t + f64::from(host().local_tz_offset_ms(t))
    } else {
        t
    };
    Value::from_number(date_field(base, field)).to_bits()
}
/// The time `date.setTime` sets when `val` converts without running JS, else `None`.
fn set_time_arg(val: Value) -> Option<f64> {
    if val.is_number() {
        return Some(val.as_f64().unwrap_or(f64::NAN));
    }
    if val.is_undefined() {
        return Some(f64::NAN);
    }
    if val.is_null() {
        return Some(0.0);
    }
    if val.is_bool() {
        return Some(if val == Value::TRUE { 1.0 } else { 0.0 });
    }
    None
}
/// `date.setTime(value)` for a primitive value, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_date_set_time(date: u64, arg: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(date).as_object() else {
        return SENTINEL;
    };
    if vm.heap.kind_of(id) != ObjectKind::Date {
        return SENTINEL;
    }
    let Some(time) = set_time_arg(Value::from_bits(arg)) else {
        return SENTINEL;
    };
    let clipped = dm::time_clip(time);
    vm.heap.set_payload(id, clipped.to_bits());
    Value::from_number(clipped).to_bits()
}
/// `date.toISOString()` on a valid real `Date`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_date_to_iso(date: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(date).as_object() else {
        return SENTINEL;
    };
    if vm.heap.kind_of(id) != ObjectKind::Date {
        return SENTINEL;
    }
    let t = f64::from_bits(vm.heap.get_word(id.raw(), 2));
    let Ok(text) = dm::to_iso_string(t) else {
        return SENTINEL;
    };
    let s = vm.heap.strings.intern_ascii(text.as_bytes());
    Value::from_string(s).to_bits()
}
/// `Boolean.prototype.toString` on a boolean, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_bool_to_string(this: u64) -> u64 {
    let vm = vm();
    let val = Value::from_bits(this);
    if !val.is_bool() {
        return SENTINEL;
    }
    let s = vm.heap.strings.intern_ascii(if val == Value::TRUE {
        b"true"
    } else {
        b"false"
    });
    Value::from_string(s).to_bits()
}
/// `key in obj` where every object on the chain is plain, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_in(key: u64, obj: u64) -> i32 {
    let vm = vm();
    rt().helper_calls[14] += 1;
    let Some(id) = Value::from_bits(obj).as_object() else {
        return -1;
    };
    let (kind, _, flags) = vm.heap.callee_words(id);
    if kind == ObjectKind::Ordinary
        && flags & crate::heap::FLAG_EXOTIC == 0
        && vm.heap.elements_of(id).is_none()
        && let Some(s) = Value::from_bits(key).as_string()
    {
        let shape = vm.heap.shape_of(id);
        if shape.is_dynamic() {
            let known = u64::from(shape.0) << 32 | u64::from(s.0);
            let e = named_cache()[named_cache_slot(shape.0, s.0)];
            if e.known == known
                && e.gc == vm.heap.gc_count() as u32
                && e.slot < super::pure::ABSENT_NAMED_OBJ
            {
                return 1;
            }
        }
    }
    __slow_h_in(key, obj)
}
/// Slow path for `h_in`: resolves the key, fills caches and walks plain prototype chains.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_in(key: u64, obj: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return -1;
    };
    let key_val = Value::from_bits(key);
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Ordinary
        && header.elements.is_none()
        && header.shape.is_dynamic()
        && header.flags & crate::heap::FLAG_EXOTIC == 0
    {
        let proto = header.proto;
        let own = match (key_val.as_string(), key_val.as_i32()) {
            (Some(s), _) => Some(s),
            (_, Some(n)) if (0..=9).contains(&n) => {
                let digit = b'0' + n as u8;
                if vm.atoms.find_bytes(&[digit]).is_some() {
                    Some(StringId(u32::from(digit) + 1))
                } else {
                    let plain = proto.is_none_or(|p| {
                        let ph = vm.heap.header(p);
                        ph.kind == ObjectKind::Ordinary
                            && ph.elements.is_none()
                            && ph.shape != ShapeId::PROXY
                            && ph.flags & crate::heap::FLAG_EXOTIC == 0
                            && ph.proto.is_none()
                    });
                    if plain {
                        return 0;
                    }
                    None
                }
            }
            _ => None,
        };
        if let Some(s) = own
            && super::pure::own_slot(vm, id, s) < super::pure::ABSENT_NAMED_OBJ
        {
            return 1;
        }
    }
    let mut digits = [0u8; INT_DIGITS];
    let (atom, index) = if let Some(s) = key_val.as_string() {
        let atom = string_to_atom(vm, s);
        (Some(atom), crate::vm::property_cold::atom_index(vm, atom))
    } else if let Some(sym) = key_val.as_symbol() {
        let atom = Atom::from_symbol(sym);
        if crate::vm::is_private_atom(atom) {
            return -1;
        }
        (Some(atom), None)
    } else if let Some(n) = key_val.as_i32() {
        let atom = vm.atoms.find_bytes(int_digits(n, 10, &mut digits));
        if n >= 0 {
            (atom, Some(n as u32))
        } else {
            (atom, None)
        }
    } else if key_val.is_undefined() || key_val.is_null() || key_val.is_bool() {
        let bytes: &[u8] = if key_val.is_undefined() {
            b"undefined"
        } else if key_val.is_null() {
            b"null"
        } else if key_val == Value::TRUE {
            b"true"
        } else {
            b"false"
        };
        (vm.atoms.find_bytes(bytes), None)
    } else {
        return -1;
    };
    let mut at = Some(id);
    while let Some(o) = at {
        let h = vm.heap.header(o);
        if h.shape == ShapeId::PROXY
            || matches!(
                h.kind,
                ObjectKind::Host | ObjectKind::Proxy | ObjectKind::TypedArray
            )
            || h.flags & crate::heap::FLAG_EXOTIC != 0
        {
            return -1;
        }
        if h.kind == ObjectKind::Array {
            if atom == Some(Atom::LENGTH) {
                return 1;
            }
            if let Some(idx) = index
                && element_present(vm, h.elements, idx)
            {
                return 1;
            }
            if h.shape != ShapeId::DENSE_ARRAY
                && let Some(a) = atom
                && vm::has_own_plain(vm, o, a)
            {
                return 1;
            }
            at = h.proto;
            continue;
        }
        let plain = matches!(
            h.kind,
            ObjectKind::Ordinary | ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn
        );
        if !plain {
            return -1;
        }
        if let Some(idx) = index
            && element_present(vm, h.elements, idx)
        {
            return 1;
        }
        if let Some(a) = atom {
            if crate::vm::prop_policy::creates_on_first_use(vm, h, a) {
                return -1;
            }
            if vm::has_own_plain(vm, o, a) {
                return 1;
            }
        }
        at = h.proto;
    }
    0
}
/// Sets a closure's `[[HomeObject]]` to `home`.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_home_object(closure: u64, home: u64) {
    crate::vm::upvalue::set_closure_home(vm(), Value::from_bits(closure), Value::from_bits(home));
}
/// A closure's super base after checking that its home object is plain.
enum SuperBase {
    Null,
    Object(ObjectId),
}
/// The prototype that `super` starts from, or `None` when the interpreter must do it.
fn super_base_of(vm: &Vm, closure: u32) -> Option<SuperBase> {
    let id = ObjectId::from_raw(closure)?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let home = crate::vm::upvalue::closure_home(vm, id)?;
    let hh = vm.heap.header(home);
    if hh.shape == ShapeId::PROXY
        || matches!(hh.kind, ObjectKind::Proxy | ObjectKind::Host)
        || hh.flags & crate::heap::FLAG_EXOTIC != 0
    {
        return None;
    }
    Some(match hh.proto {
        Some(proto) => SuperBase::Object(proto),
        None => SuperBase::Null,
    })
}
/// Whether `o` is a plain node whose own named properties live in its shape or dictionary.
fn plain_super_node(vm: &Vm, o: ObjectId, h: ObjHeader, atom: Atom) -> bool {
    if h.shape == ShapeId::PROXY
        || h.flags & crate::heap::FLAG_EXOTIC != 0
        || matches!(
            h.kind,
            ObjectKind::Host | ObjectKind::Proxy | ObjectKind::TypedArray
        )
        || !matches!(
            h.kind,
            ObjectKind::Ordinary
                | ObjectKind::Array
                | ObjectKind::Closure
                | ObjectKind::NativeFn
                | ObjectKind::BoundFn
        )
        || vm.global_object == Some(o)
        || h.elements.is_some_and(|e| vm.heap.elements.len(e) > 0)
    {
        return false;
    }
    h.kind != ObjectKind::Array || atom != Atom::LENGTH
}
/// `super` base of the closure: its home object's prototype, or `SENTINEL` to fall back.
#[unsafe(no_mangle)]
pub extern "C" fn h_get_super_base(closure: u32) -> u64 {
    match super_base_of(vm(), closure) {
        Some(SuperBase::Null) => Value::NULL.to_bits(),
        Some(SuperBase::Object(proto)) => Value::from_object(proto).to_bits(),
        None => SENTINEL,
    }
}
/// `super[name]` data property read for the closure, or `SENTINEL` when it needs the interpreter.
#[unsafe(no_mangle)]
pub extern "C" fn h_get_super_prop(closure: u32, recv: u64, name: u32) -> u64 {
    let _ = recv;
    let vm = vm();
    let Some(SuperBase::Object(start)) = super_base_of(vm, closure) else {
        return SENTINEL;
    };
    let atom = atom_of(name);
    let mut at = Some(start);
    let mut hops = 0u32;
    while let Some(o) = at {
        if hops >= 16 {
            return SENTINEL;
        }
        hops += 1;
        let h = vm.heap.header(o);
        if !plain_super_node(vm, o, h, atom)
            || crate::vm::prop_policy::creates_on_first_use(vm, h, atom)
        {
            return SENTINEL;
        }
        if let Some((flags, value, _)) = crate::vm::property::own_private(vm, o, atom) {
            if flags.is_accessor() || value.is_empty() {
                return SENTINEL;
            }
            return value.to_bits();
        }
        at = h.proto;
    }
    Value::UNDEFINED.to_bits()
}
/// Whether dense `elements` holds `index`.
fn element_present(vm: &Vm, elements: Option<crate::value::ElementsId>, index: u32) -> bool {
    elements
        .and_then(|e| vm.heap.elements.get_elem(e, index))
        .is_some_and(|v| !v.is_empty())
}
pub(super) fn map_entry(map: u64, key: u64) -> Option<Option<Value>> {
    vm::map_entry(vm(), Value::from_bits(map), Value::from_bits(key))
}

/// Negative, zero or positive like the order of two strings.
#[unsafe(no_mangle)]
pub extern "C" fn h_str_order(a: u64, b: u64) -> i32 {
    let (a, b) = (Value::from_bits(a), Value::from_bits(b));
    match (a.as_string(), b.as_string()) {
        (Some(a), Some(b)) => vm().heap.strings.compare(a, b) as i32,
        _ => 0,
    }
}
/// `text.charAt(index)`.
#[unsafe(no_mangle)]
pub extern "C" fn h_char(text: u64, index: i32) -> u64 {
    match h_char_at(text, index) {
        SENTINEL => Value::from_string(StringId::EMPTY).to_bits(),
        one => one,
    }
}
/// `text.charCodeAt(index)`.
#[unsafe(no_mangle)]
pub extern "C" fn h_char_code(text: u64, index: i32) -> u64 {
    let unit = Value::from_bits(text)
        .as_string()
        .filter(|_| index >= 0)
        .and_then(|id| vm().heap.strings.code_unit_for_index(id, index as u32));
    unit.map_or(Value::from_number(f64::NAN), |unit| {
        Value::from_i32(unit.into())
    })
    .to_bits()
}
/// `array.pop()` for a dense array of the usual kind, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_pop(array: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(array).as_object() else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    let blocked = FLAG_EXTENSIBLE | FLAG_IS_PROTO | crate::heap::FLAG_SHARED_ELEMENTS;
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.flags & blocked != FLAG_EXTENSIBLE
    {
        return SENTINEL;
    }
    let Some(mut slot) = header
        .elements
        .and_then(|e| vm.heap.elements.get_mut_same_bytes(e))
    else {
        return Value::UNDEFINED.to_bits();
    };
    match &mut *slot {
        ElementsKind::Empty => Value::UNDEFINED.to_bits(),
        ElementsKind::PackedI32(v) => v.pop().map_or(Value::UNDEFINED, Value::from_i32).to_bits(),
        ElementsKind::InlineI32 { len, data } => {
            if *len == 0 {
                Value::UNDEFINED.to_bits()
            } else {
                *len -= 1;
                Value::from_i32(data[usize::from(*len)]).to_bits()
            }
        }
        ElementsKind::PackedF64(v) => v.pop().map_or(Value::UNDEFINED, Value::from_f64).to_bits(),
        ElementsKind::PackedValues(v) if v.last().is_none_or(|v| !v.is_empty()) => {
            v.pop().unwrap_or(Value::UNDEFINED).to_bits()
        }
        ElementsKind::InlineValue(v) if !v.is_empty() => {
            let out = *v;
            *slot = ElementsKind::Empty;
            out.to_bits()
        }
        _ => SENTINEL,
    }
}
/// `array.shift()` for a plain extensible dense array, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_shift(array: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(array).as_object() else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    let blocked = crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_SHARED_ELEMENTS
        | FLAG_IS_PROTO;
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
        || header.flags & blocked != 0
        || header.flags & FLAG_EXTENSIBLE == 0
        || !crate::vm::inherits_no_index(vm, header.proto)
    {
        return SENTINEL;
    }
    let Some(eid) = header.elements else {
        return Value::UNDEFINED.to_bits();
    };
    let len = {
        let Some(kind) = vm.heap.elements.get(eid) else {
            return SENTINEL;
        };
        if matches!(kind, ElementsKind::Sparse(_)) {
            return SENTINEL;
        }
        kind.len()
    };
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(len)).is_err() {
        return SENTINEL;
    }
    let Some(mut slot) = vm.heap.elements.get_mut_same_bytes(eid) else {
        return SENTINEL;
    };
    crate::builtins::array_ops::shift_dense(&mut slot)
        .unwrap_or(Value::UNDEFINED)
        .to_bits()
}
/// Whether `header` is a stock extensible dense array whose prototype chain has no indices.
fn plain_mutable_dense(vm: &mut Vm, header: ObjHeader) -> bool {
    let blocked = crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_SHARED_ELEMENTS
        | FLAG_IS_PROTO;
    header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.proto == vm.intrinsics.array_proto
        && header.flags & blocked == 0
        && header.flags & FLAG_EXTENSIBLE != 0
        && crate::vm::inherits_no_index(vm, header.proto)
}
/// `array.reverse()` in place for a plain extensible dense array, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_reverse(this: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(this).as_object() else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    if !plain_mutable_dense(vm, header) {
        return SENTINEL;
    }
    let Some(eid) = header.elements else {
        return this;
    };
    let len = match vm.heap.elements.get(eid) {
        Some(ElementsKind::Sparse(_)) | None => return SENTINEL,
        Some(kind) => kind.len(),
    };
    if len > 60_000 {
        return SENTINEL;
    }
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(len / 2)).is_err() {
        return SENTINEL;
    }
    let Some(mut slot) = vm.heap.elements.get_mut_same_bytes(eid) else {
        return SENTINEL;
    };
    // Holes stay holes; the clean prototype chain has no indexed properties.
    match &mut *slot {
        ElementsKind::Empty => {}
        ElementsKind::PackedI32(v) => v.reverse(),
        ElementsKind::PackedF64(v) => v.reverse(),
        ElementsKind::PackedValues(v) => v.reverse(),
        ElementsKind::InlineI32 { len, data } => {
            let count = usize::from(*len).min(3);
            data[..count].reverse();
        }
        ElementsKind::InlineValue(_) => {}
        ElementsKind::Sparse(_) => return SENTINEL,
    }
    this
}
/// Clamps a fill bound into `0..=len` as `Array.prototype.fill` requires.
fn fill_clamp(len: u32, n: i32) -> u32 {
    if n < 0 {
        let sum = i64::from(len) + i64::from(n);
        if sum <= 0 { 0 } else { sum as u32 }
    } else {
        (n as u32).min(len)
    }
}
/// Reads a `fill` bound: `default` when the argument is absent, else its i32 value.
fn fill_bound(argc: i32, need: i32, bits: u64, default: u32) -> Option<i32> {
    let v = Value::from_bits(bits);
    if argc < need || v.is_undefined() {
        return Some(default as i32);
    }
    v.as_i32()
}
/// Writes `val` into `start..end` of dense `slot`, promoting storage when needed.
fn fill_dense(slot: &mut ElementsKind, start: usize, end: usize, val: Value) -> bool {
    if let ElementsKind::PackedI32(v) = slot
        && val.is_i32()
    {
        v[start..end].fill(val.as_i32_unchecked());
        return true;
    }
    if val.is_number() {
        if matches!(slot, ElementsKind::PackedI32(_)) && !slot.promote_to_f64() {
            return false;
        }
        if let ElementsKind::PackedF64(v) = slot {
            v[start..end].fill(val.as_f64().unwrap_or(f64::NAN));
            return true;
        }
    }
    if !slot.promote_to_values() {
        return false;
    }
    let ElementsKind::PackedValues(v) = slot else {
        return false;
    };
    v[start..end].fill(val);
    true
}
/// `array.fill(value, start, end)` for a plain extensible dense array, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_fill(this: u64, value: u64, start: u64, end: u64, argc: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(this).as_object() else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    if !plain_mutable_dense(vm, header) {
        return SENTINEL;
    }
    let val = Value::from_bits(value);
    if val.is_empty() {
        return SENTINEL;
    }
    let len = match header.elements {
        None => 0,
        Some(eid) => match vm.heap.elements.get(eid) {
            Some(ElementsKind::Sparse(_)) | None => return SENTINEL,
            Some(kind) => kind.len(),
        },
    };
    let Some(s_i) = fill_bound(argc, 2, start, 0) else {
        return SENTINEL;
    };
    let Some(e_i) = fill_bound(argc, 3, end, len) else {
        return SENTINEL;
    };
    let s = fill_clamp(len, s_i);
    let e = fill_clamp(len, e_i);
    if s >= e {
        return this;
    }
    let count = e - s;
    if count > 60_000 {
        return SENTINEL;
    }
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(count)).is_err() {
        return SENTINEL;
    }
    let Some(eid) = header.elements else {
        return this;
    };
    let Some(mut slot) = vm.heap.elements.get_mut(eid) else {
        return SENTINEL;
    };
    if !fill_dense(&mut slot, s as usize, e as usize, val) {
        return SENTINEL;
    }
    this
}
/// Whether `slot` can be spliced at `start` without holes or sparse storage.
fn splice_ok(slot: &ElementsKind, start: u32) -> bool {
    match slot {
        ElementsKind::PackedI32(_)
        | ElementsKind::PackedF64(_)
        | ElementsKind::InlineI32 { .. }
        | ElementsKind::Empty => true,
        ElementsKind::PackedValues(data) => !data
            .get(start as usize..)
            .is_some_and(|slice| slice.iter().any(|value| value.is_empty())),
        ElementsKind::InlineValue(value) => start > 0 || !value.is_empty(),
        ElementsKind::Sparse(_) => false,
    }
}
/// Replaces `del` elements at `start` with `item`, returning what was removed.
fn splice_one(
    vm: &mut Vm,
    eid: crate::value::ElementsId,
    start: u32,
    del: u32,
    item: Value,
) -> Option<ElementsKind> {
    let mut slot = vm.heap.elements.get_mut(eid)?;
    if del == 1 {
        let old = slot.get(start)?;
        if old.is_empty() {
            return None;
        }
        slot.set(start, item);
        return Some(crate::builtins::array_ops::kind_from_values(&[old]));
    }
    let len = u64::from(slot.len());
    crate::builtins::array_ops::splice_dense(&mut slot, start, del, &[item], len)
}
/// `this.splice(start, deleteCount, item)` for a plain dense array, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_splice3(this: u64, start: u64, delete_count: u64, item: u64) -> u64 {
    let vm = vm();
    let this_val = Value::from_bits(this);
    let Some(id) = this_val.as_object() else {
        return SENTINEL;
    };
    let mut header = vm.heap.header(id);
    let bad = crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_SHARED_ELEMENTS
        | crate::heap::FLAG_IS_PROTO;
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
        || header.flags & bad != 0
        || header.flags & FLAG_EXTENSIBLE == 0
        || !crate::builtins::array::makes_plain_arrays(vm, this_val)
        || !crate::vm::inherits_no_index(vm, header.proto)
    {
        return SENTINEL;
    }
    let item = Value::from_bits(item);
    if item.is_empty() {
        return SENTINEL;
    }
    let epoch = vm.heap.shapes.global_proto_epoch();
    if *super::array_species_epoch() != epoch {
        if !super::clean_array_species(vm) {
            return SENTINEL;
        }
        *super::array_species_epoch() = vm.heap.shapes.global_proto_epoch();
    }
    let (Some(start_i), Some(count_i)) = (
        Value::from_bits(start).as_i32(),
        Value::from_bits(delete_count).as_i32(),
    ) else {
        return SENTINEL;
    };
    let len = header.elements.map_or(0, |e| vm.heap.elements.len(e));
    if len >= 60_000 {
        return SENTINEL;
    }
    let s = if start_i < 0 {
        let sum = i64::from(len) + i64::from(start_i);
        if sum <= 0 { 0 } else { sum as u32 }
    } else {
        (start_i as u32).min(len)
    };
    let remaining = len - s;
    let del = if count_i <= 0 {
        0
    } else {
        (count_i as u32).min(remaining)
    };
    if let Some(eid) = header.elements
        && !vm
            .heap
            .elements
            .get(eid)
            .is_some_and(|kind| splice_ok(kind, s))
    {
        return SENTINEL;
    }
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(remaining) + 1).is_err() {
        return SENTINEL;
    }
    let Some(eid) = header.elements else {
        let kind = crate::builtins::array_ops::kind_from_values(&[item]);
        header.elements = Some(vm.heap.alloc_elements(kind));
        vm.heap.set_header(id, &header);
        return new_array_kind(vm, ElementsKind::Empty);
    };
    let Some(deleted) = splice_one(vm, eid, s, del, item) else {
        return SENTINEL;
    };
    let kind = if deleted.is_empty() {
        ElementsKind::Empty
    } else {
        deleted
    };
    new_array_kind(vm, kind)
}
/// Appends `count` spilled Values at `ptr` to a plain dense array, else `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_push_buf(array: u64, ptr: u32, count: u32) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(array).as_object() else {
        return -1;
    };
    let mut header = vm.heap.header(id);
    let plain = FLAG_EXTENSIBLE | FLAG_IS_PROTO | 0b110 | crate::heap::FLAG_SHARED_ELEMENTS;
    if count > 8
        || header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.flags & plain != FLAG_EXTENSIBLE
        || header.flags & crate::heap::FLAG_EXOTIC != 0
    {
        return -1;
    }
    let len = match header.elements {
        None => 0,
        Some(eid) => match vm.heap.elements.get(eid) {
            Some(ElementsKind::Sparse(_)) | None => return -1,
            Some(kind) => kind.len(),
        },
    };
    if len + count > 60_000 {
        return -1;
    }
    let mut index = len;
    while index < len + count {
        if !crate::vm::ic::inherits_no_index_at(vm, header.proto, index) {
            return -1;
        }
        index += 1;
    }
    if count == 0 {
        return len as i32;
    }
    let mut values: smallvec::SmallVec<[Value; 8]> =
        smallvec::SmallVec::with_capacity(count as usize);
    for k in 0..count {
        // SAFETY: compiled code spilled `count` Values at `ptr` in linear memory.
        let bits = unsafe { *(ptr as usize as *const u64).add(k as usize) };
        values.push(Value::from_bits(bits));
    }
    let Some(eid) = header.elements else {
        let kind = crate::builtins::array_ops::kind_from_values(&values);
        header.elements = Some(vm.heap.alloc_elements(kind));
        vm.heap.set_header(id, &header);
        return count as i32;
    };
    let Some(mut slot) = vm.heap.elements.get_mut(eid) else {
        return -1;
    };
    crate::builtins::array_ops::push_dense(&mut slot, &values).map_or(-1, |n| n as i32)
}
/// `array.length = n` for a dense plain array when it only shrinks, else 0.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_array_len(obj: u64, val: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return 0;
    };
    let Some(new_len) = Value::from_bits(val).as_i32().filter(|&n| n >= 0) else {
        return 0;
    };
    let new_len = new_len as u32;
    let header = vm.heap.header(id);
    let blocked = crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_SHARED_ELEMENTS
        | FLAG_IS_PROTO;
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.flags & blocked != 0
    {
        return 0;
    }
    let Some(elements) = header.elements else {
        return i32::from(new_len == 0);
    };
    let Some(mut slot) = vm.heap.elements.get_mut_same_bytes(elements) else {
        return 0;
    };
    let old_len = slot.len();
    if new_len == old_len {
        return 1;
    }
    if new_len > old_len {
        return 0;
    }
    let target = new_len as usize;
    if target == 0
        && matches!(
            &*slot,
            ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_)
        )
    {
        *slot = ElementsKind::Empty;
        return 1;
    }
    match &mut *slot {
        ElementsKind::Empty => {}
        ElementsKind::PackedI32(data) => data.truncate(target),
        ElementsKind::PackedF64(data) => data.truncate(target),
        ElementsKind::PackedValues(data) => data.truncate(target),
        ElementsKind::InlineI32 { len, .. } => *len = target as u8,
        ElementsKind::InlineValue(_) => {}
        ElementsKind::Sparse(map) => map.shrink(new_len),
    }
    1
}
/// Appends every element of dense array `src` to dense array `dst`, else -1 for the engine.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_push_all(dst: u64, src: u64) -> i32 {
    let vm = vm();
    let Some(dst_id) = Value::from_bits(dst).as_object() else {
        return -1;
    };
    let mut dh = vm.heap.header(dst_id);
    let dst_blocked = FLAG_EXTENSIBLE | FLAG_IS_PROTO | crate::heap::FLAG_SHARED_ELEMENTS;
    if dh.kind != ObjectKind::Array
        || dh.shape != ShapeId::DENSE_ARRAY
        || dh.flags & dst_blocked != FLAG_EXTENSIBLE
    {
        return -1;
    }
    let dst_len = match dh.elements.and_then(|e| vm.heap.elements.get(e)) {
        None | Some(ElementsKind::Empty) => 0,
        Some(ElementsKind::PackedI32(v)) => v.len(),
        Some(ElementsKind::PackedF64(v)) => v.len(),
        Some(ElementsKind::PackedValues(v)) => v.len(),
        Some(ElementsKind::InlineI32 { len, .. }) => usize::from(*len),
        Some(ElementsKind::InlineValue(_)) => 1,
        Some(ElementsKind::Sparse(_)) => return -1,
    };
    let sv = Value::from_bits(src);
    if sv.is_null() || sv.is_undefined() {
        return dst_len as i32;
    }
    let Some(src_id) = sv.as_object() else {
        return -1;
    };
    if src_id == dst_id {
        return -1;
    }
    let sh = vm.heap.header(src_id);
    if sh.kind != ObjectKind::Array || sh.shape != ShapeId::DENSE_ARRAY {
        return -1;
    }
    let Some(src_el) = sh.elements else {
        return dst_len as i32;
    };
    let src_len = match vm.heap.elements.get(src_el) {
        None | Some(ElementsKind::Empty) => return dst_len as i32,
        // A hole may see indexed properties of prototypes, which only the engine reads.
        Some(ElementsKind::PackedValues(v)) if v.iter().any(|v| v.is_empty()) => return -1,
        Some(ElementsKind::InlineValue(v)) if v.is_empty() => return -1,
        Some(ElementsKind::Sparse(_)) => return -1,
        Some(ElementsKind::PackedI32(v)) => v.len(),
        Some(ElementsKind::PackedF64(v)) => v.len(),
        Some(ElementsKind::PackedValues(v)) => v.len(),
        Some(ElementsKind::InlineI32 { len, .. }) => usize::from(*len),
        Some(ElementsKind::InlineValue(_)) => 1,
    };
    if src_len == 0 {
        return dst_len as i32;
    }
    if dst_len + src_len > 60_000 {
        return -1;
    }
    if vm.fuel != u64::MAX && vm.charge_work(src_len as u64).is_err() {
        return -1;
    }
    if dst_len == 0 {
        let Some(kind) = vm.heap.elements.get(src_el).cloned() else {
            return dst_len as i32;
        };
        match dh.elements {
            None => {
                dh.elements = Some(vm.heap.alloc_elements(kind));
                vm.heap.set_header(dst_id, &dh);
            }
            Some(dst_el) => {
                let Some(mut slot) = vm.heap.elements.get_mut(dst_el) else {
                    return -1;
                };
                *slot = kind;
            }
        }
        return src_len as i32;
    }
    let Some(dst_el) = dh.elements else {
        return -1;
    };
    if !matches!(
        (vm.heap.elements.get(dst_el), vm.heap.elements.get(src_el),),
        (
            Some(ElementsKind::PackedI32(_)),
            Some(ElementsKind::PackedI32(_))
        ) | (
            Some(ElementsKind::PackedF64(_)),
            Some(ElementsKind::PackedF64(_))
        ) | (
            Some(ElementsKind::PackedValues(_)),
            Some(ElementsKind::PackedValues(_))
        )
    ) {
        return -1;
    }
    // Borrow `src` only after `dst`'s buffer is local, so both can be held at once.
    let mut dst_kind = {
        let Some(mut slot) = vm.heap.elements.get_mut(dst_el) else {
            return -1;
        };
        core::mem::replace(&mut *slot, ElementsKind::Empty)
    };
    let extended = match (&mut dst_kind, vm.heap.elements.get(src_el)) {
        (ElementsKind::PackedI32(d), Some(ElementsKind::PackedI32(s))) => {
            d.extend_from_slice(s);
            true
        }
        (ElementsKind::PackedF64(d), Some(ElementsKind::PackedF64(s))) => {
            d.extend_from_slice(s);
            true
        }
        (ElementsKind::PackedValues(d), Some(ElementsKind::PackedValues(s))) => {
            d.extend_from_slice(s);
            true
        }
        _ => false,
    };
    if let Some(mut slot) = vm.heap.elements.get_mut(dst_el) {
        core::mem::swap(&mut *slot, &mut dst_kind);
    }
    if !extended {
        return -1;
    }
    (dst_len + src_len) as i32
}
/// What `arguments` gives for a position it does not have, or `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_no_argument() -> u64 {
    let vm = vm();
    match vm.intrinsics.object_proto {
        Some(proto) if vm::has_no_elements(vm, Some(proto)) => Value::UNDEFINED.to_bits(),
        _ => SENTINEL,
    }
}
/// Whether `id` and its prototypes are plain and lack `atom` (all of them when `None`).
fn no_property_at(vm: &Vm, id: ObjectId, atom: Option<Atom>) -> bool {
    let mut at = Some(id);
    while let Some(o) = at {
        let h = vm.heap.header(o);
        if !matches!(h.kind, ObjectKind::Ordinary | ObjectKind::Array) || h.shape == ShapeId::PROXY
        {
            return false;
        }
        if let Some(atom) = atom
            && let Some((flags, value, _)) = crate::vm::property::own_private(vm, o, atom)
        {
            return !flags.is_accessor() && value.is_undefined();
        }
        at = h.proto;
    }
    true
}
/// What an array gives for a position it does not have, or `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_no_element(array: u64, index: i32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(array).as_object() else {
        return SENTINEL;
    };
    if index >= 0 {
        if vm.heap.header(id).kind == ObjectKind::Array {
            return if vm::no_inherited_elements(vm, id) {
                Value::UNDEFINED.to_bits()
            } else {
                SENTINEL
            };
        }
        let digits = &mut [0; INT_DIGITS];
        let atom = vm.atoms.find_bytes(int_digits(index, 10, digits));
        return if vm::no_inherited_elements(vm, id) && no_property_at(vm, id, atom) {
            Value::UNDEFINED.to_bits()
        } else {
            SENTINEL
        };
    }
    let header = vm.heap.header(id);
    let dense = header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY;
    let ordinary = header.kind == ObjectKind::Ordinary && header.shape != ShapeId::PROXY;
    if !dense && !ordinary {
        return SENTINEL;
    }
    let digits = &mut [0; INT_DIGITS];
    let atom = vm.atoms.find_bytes(int_digits(index, 10, digits));
    if no_property_at(vm, id, atom) {
        Value::UNDEFINED.to_bits()
    } else {
        SENTINEL
    }
}
/// The well-known `Symbol.iterator` atom.
const ITERATOR: Atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_ITERATOR);
/// Collection iterator tags from `builtins::collections::weak`, which are module-private there.
const MAP_KEYS_TAG: u32 = 0x4b53_6301;
const MAP_VALUES_TAG: u32 = 0x4b53_6302;
const MAP_ENTRIES_TAG: u32 = 0x4b53_6303;
const SET_VALUES_TAG: u32 = 0x4b53_6304;
const SET_ENTRIES_TAG: u32 = 0x4b53_6305;
/// What spreading one spilled value appends, when reading it runs no page code.
#[derive(Clone, Copy)]
enum SpreadSource {
    Array(ObjectId),
    Set(ObjectId),
    Map(ObjectId),
    MapIter(ObjectId),
    SetIter(ObjectId),
    ArrayIter(ObjectId),
    Text(StringId),
}
/// Inline buffer for spread inputs so short spreads avoid a heap `Vec`.
type SpreadOut = smallvec::SmallVec<[Value; 16]>;
/// Builds the array of `[...values]` from `count` spilled values, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_spread(ptr: u32, count: u32) -> u64 {
    let _awake = awake();
    let vm = vm();
    let base = vm.enter_roots();
    if count == 1 {
        // SAFETY: compiled code spilled the Value at `ptr` in linear memory.
        let only = Value::from_bits(unsafe { *(ptr as usize as *const u64) });
        vm.root_temp(only);
        if let Some(id) = only.as_object()
            && let Some(kind) = dense_array_kind(vm, id)
        {
            let array = crate::vm::new_array(vm, kind);
            vm.exit_roots(base);
            return array.to_bits();
        }
    }
    let mut out = SpreadOut::new();
    if !flatten_spread_fast(vm, ptr, count, &mut out) {
        vm.exit_roots(base);
        return SENTINEL;
    }
    if vm.fuel != u64::MAX && vm.charge_work(out.len() as u64).is_err() {
        vm.exit_roots(base);
        return SENTINEL;
    }
    let kind = crate::builtins::array_ops::kind_from_values(&out);
    let array = crate::vm::new_array(vm, kind);
    vm.exit_roots(base);
    array.to_bits()
}
/// Calls `callee(...args)` for a spread call, or `holder_mode != 0` for a holder array, else
/// `SENTINEL` when flattening has to run in the interpreter.
#[unsafe(no_mangle)]
pub extern "C" fn h_call_spread(
    callee: u64,
    this: u64,
    ptr: u32,
    count: u32,
    holder_mode: i32,
) -> u64 {
    let _awake = awake();
    let vm = vm();
    let (callee, this) = (Value::from_bits(callee), Value::from_bits(this));
    let base = vm.enter_roots();
    vm.root_temp(callee);
    vm.root_temp(this);
    // One dense array's elements go straight into the call window, with no intermediate buffer.
    let direct = if holder_mode != 0 {
        // SAFETY: compiled code spilled the holder Value at `ptr` in linear memory.
        let holder = Value::from_bits(unsafe { *(ptr as usize as *const u64) });
        vm.root_temp(holder);
        dense_holder_array(vm, holder)
    } else if count == 1 {
        // SAFETY: compiled code spilled the Value at `ptr` in linear memory.
        let only = Value::from_bits(unsafe { *(ptr as usize as *const u64) });
        vm.root_temp(only);
        dense_spread_array(vm, only)
    } else {
        None
    };
    if let Some((elements, len)) = direct {
        let at = vm.register_top();
        let slots = 2 + len;
        if at + slots >= REGS_CAP {
            vm.exit_roots(base);
            return Value::EMPTY.to_bits();
        }
        vm.claim_registers(at + slots);
        let heap = &vm.heap;
        let regs = &mut vm.regs;
        regs[at] = callee;
        regs[at + 1] = this;
        let dst = &mut regs[at + 2..at + slots];
        match elements.and_then(|e| heap.elements.get(e)) {
            Some(ElementsKind::PackedValues(values)) => dst.copy_from_slice(values),
            Some(ElementsKind::PackedI32(values)) => {
                for (slot, &item) in dst.iter_mut().zip(values.iter()) {
                    *slot = Value::from_i32(item);
                }
            }
            Some(ElementsKind::PackedF64(values)) => {
                for (slot, &item) in dst.iter_mut().zip(values.iter()) {
                    *slot = Value::from_f64(item);
                }
            }
            Some(ElementsKind::InlineI32 { len: n, data }) => {
                for (slot, &item) in dst.iter_mut().zip(ElementsKind::inline_i32_slice(*n, data)) {
                    *slot = Value::from_i32(item);
                }
            }
            Some(ElementsKind::InlineValue(value)) => {
                if let Some(slot) = dst.first_mut() {
                    *slot = *value;
                }
            }
            _ => {}
        }
        vm.exit_roots(base);
        return call_spread_window(vm, at, len);
    }
    if holder_mode != 0 {
        // A holder that is not a dense array cannot be spread without the interpreter.
        vm.exit_roots(base);
        return Value::EMPTY.to_bits();
    }
    let mut out = SpreadOut::new();
    if !flatten_spread_fast(vm, ptr, count, &mut out) {
        vm.exit_roots(base);
        return Value::EMPTY.to_bits();
    }
    let at = vm.register_top();
    let slots = 2 + out.len();
    if at + slots >= REGS_CAP {
        vm.exit_roots(base);
        return Value::EMPTY.to_bits();
    }
    vm.claim_registers(at + slots);
    vm.regs[at] = callee;
    vm.regs[at + 1] = this;
    vm.regs[at + 2..at + slots].copy_from_slice(&out);
    vm.exit_roots(base);
    call_spread_window(vm, at, out.len())
}
/// Calls the call window at `at` and drops its arguments after a normal result.
fn call_spread_window(vm: &mut Vm, at: usize, argc: usize) -> u64 {
    let bits = super::fallback::h_call(at as u32, argc as u32);
    if bits != SENTINEL
        && let Some(frame) = vm.frames.last_mut()
    {
        frame.set_reg_end(at as u32);
    }
    bits
}
/// A dense plain array spread from, as its element store and length, when readable in place.
fn dense_spread_array(
    vm: &mut Vm,
    value: Value,
) -> Option<(Option<crate::value::ElementsId>, usize)> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || !plain_array_fast_ok(vm, id, header) {
        return None;
    }
    let len = header
        .elements
        .and_then(|e| vm.heap.elements.get(e))
        .map_or(0, |kind| kind.len() as usize);
    Some((header.elements, len))
}
/// A dense argument holder's element store and length, when it is an array of exact length.
fn dense_holder_array(vm: &Vm, value: Value) -> Option<(Option<crate::value::ElementsId>, usize)> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let length = crate::vm::property::current_array_length(vm, id, header, Atom::LENGTH);
    let Some(elements) = header.elements else {
        return (length.as_f64() == Some(0.0)).then_some((None, 0));
    };
    let kind = vm.heap.elements.get(elements)?;
    let len = kind.len() as usize;
    match kind {
        ElementsKind::Sparse(_) => return None,
        ElementsKind::PackedValues(values) if values.iter().any(|v| v.is_empty()) => return None,
        _ => {}
    }
    (len as f64 == length.as_f64().unwrap_or(-1.0)).then_some((Some(elements), len))
}
/// Appends what spreading each spilled value yields, or returns `false` before it changes
/// anything. The caller must have an active root frame.
fn flatten_spread_fast(vm: &mut Vm, ptr: u32, count: u32, out: &mut SpreadOut) -> bool {
    let count = count as usize;
    let mut inputs: smallvec::SmallVec<[Value; 16]> = smallvec::SmallVec::with_capacity(count);
    for k in 0..count {
        // SAFETY: compiled code spilled `count` Values at `ptr` in linear memory.
        inputs.push(Value::from_bits(unsafe {
            *(ptr as usize as *const u64).add(k)
        }));
    }
    for &value in &inputs {
        vm.root_temp(value);
    }
    let mut plans: smallvec::SmallVec<[SpreadSource; 16]> =
        smallvec::SmallVec::with_capacity(count);
    for &value in &inputs {
        let Some(source) = spread_source(vm, value) else {
            return false;
        };
        plans.push(source);
    }
    for &plan in &plans {
        match plan {
            SpreadSource::Array(id) => {
                let start = out.len();
                if let Some(kind) = vm
                    .heap
                    .header(id)
                    .elements
                    .and_then(|e| vm.heap.elements.get(e))
                {
                    match kind {
                        ElementsKind::PackedValues(values) => out.extend_from_slice(values),
                        ElementsKind::PackedI32(values) => {
                            out.extend(values.iter().map(|&v| Value::from_i32(v)));
                        }
                        ElementsKind::PackedF64(values) => {
                            out.extend(values.iter().map(|&v| Value::from_f64(v)));
                        }
                        ElementsKind::InlineI32 { len: n, data } => {
                            out.extend(
                                ElementsKind::inline_i32_slice(*n, data)
                                    .iter()
                                    .map(|&v| Value::from_i32(v)),
                            );
                        }
                        ElementsKind::InlineValue(v) => out.push(*v),
                        ElementsKind::Empty | ElementsKind::Sparse(_) => {}
                    }
                }
                root_spread(vm, out, start);
            }
            SpreadSource::Set(id) => drain_set(vm, id, out),
            SpreadSource::Map(id) => drain_map(vm, id, out),
            SpreadSource::MapIter(id) => drain_collection_iter(vm, id, true, out),
            SpreadSource::SetIter(id) => drain_collection_iter(vm, id, false, out),
            SpreadSource::ArrayIter(id) => drain_array_iter(vm, id, out),
            SpreadSource::Text(id) => {
                let start = out.len();
                if let Some(bytes) = vm.heap.strings.as_latin1(id) {
                    out.extend(
                        bytes
                            .iter()
                            .map(|&b| Value::from_string(StringId(u32::from(b) + 1))),
                    );
                }
                root_spread(vm, out, start);
            }
        }
    }
    true
}
/// How spreading `value` can run without page code, or `None` when the interpreter must do it.
fn spread_source(vm: &mut Vm, value: Value) -> Option<SpreadSource> {
    if let Some(id) = value.as_string() {
        let intact = crate::vm::iter::string_is_intact(vm);
        let ascii = vm
            .heap
            .strings
            .as_latin1(id)
            .is_some_and(|bytes| bytes.is_ascii());
        return (intact && ascii).then_some(SpreadSource::Text(id));
    }
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Array => plain_array_fast_ok(vm, id, header).then_some(SpreadSource::Array(id)),
        ObjectKind::Set => crate::vm::iter::is_plain_set(vm, id).then_some(SpreadSource::Set(id)),
        ObjectKind::Map => crate::vm::iter::is_plain_map(vm, id).then_some(SpreadSource::Map(id)),
        ObjectKind::Ordinary => ordinary_spread_source(vm, value, id, header),
        _ => None,
    }
}
/// Which intrinsics iterator `id` is, when calling it runs no page code.
fn ordinary_spread_source(
    vm: &Vm,
    value: Value,
    id: ObjectId,
    header: ObjHeader,
) -> Option<SpreadSource> {
    let map = vm.intrinsics.map_iterator;
    if matches!(
        header.aux_u32,
        MAP_KEYS_TAG | MAP_VALUES_TAG | MAP_ENTRIES_TAG
    ) && collection_target_ok(vm, id, header, ObjectKind::Map)
        && iterator_methods(vm, value, header, map.proto, map.next)
    {
        return Some(SpreadSource::MapIter(id));
    }
    let set = vm.intrinsics.set_iterator;
    if matches!(header.aux_u32, SET_VALUES_TAG | SET_ENTRIES_TAG)
        && collection_target_ok(vm, id, header, ObjectKind::Set)
        && iterator_methods(vm, value, header, set.proto, set.next)
    {
        return Some(SpreadSource::SetIter(id));
    }
    let array = vm.intrinsics.array_iterator;
    if vm.intrinsics.array_iterator_shape == Some(header.shape)
        && header.kind == ObjectKind::Ordinary
        && header.shape != ShapeId::PROXY
        && header.inline_cap >= 3
        && iterator_methods(vm, value, header, array.proto, array.next)
        && array_target_ok(vm, id)
    {
        return Some(SpreadSource::ArrayIter(id));
    }
    None
}
/// Whether `value` resolves `@@iterator` to the self-returning function and `next` to `next`.
fn iterator_methods(
    vm: &Vm,
    value: Value,
    header: ObjHeader,
    proto: Option<ObjectId>,
    next: Option<ObjectId>,
) -> bool {
    let (Some(proto), Some(next), Some(iterator_self)) = (proto, next, vm.intrinsics.iterator_self)
    else {
        return false;
    };
    if header.kind != ObjectKind::Ordinary
        || header.shape == ShapeId::PROXY
        || header.proto != Some(proto)
    {
        return false;
    }
    let peek = crate::vm::gale::engine::peek_property;
    peek(vm, value, ITERATOR) == Some(Value::from_object(iterator_self))
        && peek(vm, value, Atom::NEXT) == Some(Value::from_object(next))
}
/// Whether collection iterator `id` holds a hidden target of `kind` in its first inline slot.
fn collection_target_ok(vm: &Vm, id: ObjectId, header: ObjHeader, kind: ObjectKind) -> bool {
    if header.kind != ObjectKind::Ordinary || header.shape != ShapeId::DICT || header.inline_cap < 2
    {
        return false;
    }
    vm.heap
        .inline_value(id, 0)
        .as_object()
        .is_some_and(|target| vm.heap.header(target).kind == kind)
}
/// Whether an array iterator's target is a dense array its fast step can visit.
fn array_target_ok(vm: &Vm, id: ObjectId) -> bool {
    let target = vm.heap.inline_value(id, 0);
    if target.is_undefined() {
        return true;
    }
    let Some(target_id) = target.as_object() else {
        return false;
    };
    let Some(index) = vm.heap.inline_value(id, 1).as_i32() else {
        return false;
    };
    let Some(kind) = vm.heap.inline_value(id, 2).as_i32() else {
        return false;
    };
    if !(0..i32::MAX).contains(&index) || (kind != 0 && kind != 1) {
        return false;
    }
    let header = vm.heap.header(target_id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
        return false;
    }
    match header.elements.and_then(|e| vm.heap.elements.get(e)) {
        None
        | Some(ElementsKind::Empty)
        | Some(ElementsKind::PackedI32(_))
        | Some(ElementsKind::PackedF64(_))
        | Some(ElementsKind::InlineI32 { .. }) => true,
        Some(ElementsKind::PackedValues(values)) => values.iter().all(|v| !v.is_empty()),
        Some(ElementsKind::InlineValue(value)) => !value.is_empty(),
        Some(ElementsKind::Sparse(_)) => false,
    }
}
/// Whether `id` is a dense plain array whose iteration runs no page code.
fn plain_array_fast_ok(vm: &mut Vm, id: ObjectId, header: ObjHeader) -> bool {
    if header.kind != ObjectKind::Array
        || header.shape == ShapeId::DICT
        || crate::builtins::object::own_entry(vm, id, ITERATOR).is_some()
        || !crate::builtins::collections::array_fast_path_ok(vm, id)
    {
        return false;
    }
    let length = crate::vm::property::current_array_length(vm, id, header, Atom::LENGTH);
    let Some(elements) = header.elements else {
        return length.as_f64() == Some(0.0);
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return false;
    };
    match kind {
        ElementsKind::Sparse(_) => false,
        ElementsKind::PackedValues(values) if values.iter().any(|v| v.is_empty()) => false,
        _ => kind.len() as f64 == length.as_f64().unwrap_or(-1.0),
    }
}
/// Clones the compact elements of a plain dense array, for `[...only]`.
fn dense_array_kind(vm: &mut Vm, id: ObjectId) -> Option<ElementsKind> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || !plain_array_fast_ok(vm, id, header) {
        return None;
    }
    let Some(elements) = header.elements else {
        return Some(ElementsKind::Empty);
    };
    let kind = vm.heap.elements.get(elements)?;
    Some(match kind {
        ElementsKind::Empty => ElementsKind::Empty,
        ElementsKind::PackedI32(list) => ElementsKind::PackedI32(list.clone()),
        ElementsKind::PackedF64(list) => ElementsKind::PackedF64(list.clone()),
        ElementsKind::PackedValues(list) => ElementsKind::PackedValues(list.clone()),
        ElementsKind::InlineI32 { len, data } => ElementsKind::InlineI32 {
            len: *len,
            data: *data,
        },
        ElementsKind::InlineValue(value) => ElementsKind::InlineValue(*value),
        ElementsKind::Sparse(_) => return None,
    })
}
/// Roots the values appended at and after `start`, so later allocations keep them alive.
fn root_spread(vm: &mut Vm, out: &mut SpreadOut, start: usize) {
    for i in start..out.len() {
        let value = out[i];
        vm.root_temp(value);
    }
}
/// Appends the live entries of a plain `Set` to `out` in insertion order.
fn drain_set(vm: &mut Vm, id: ObjectId, out: &mut SpreadOut) {
    let payload = vm.heap.header(id).payload as u32;
    let start = out.len();
    if let Some(set) = vm.heap.sets.get_raw(payload) {
        out.extend(
            set.entries()
                .iter()
                .copied()
                .filter(|value| !value.is_empty()),
        );
    }
    root_spread(vm, out, start);
}
/// Appends each live `[key, value]` pair of a plain `Map` to `out` in insertion order.
fn drain_map(vm: &mut Vm, id: ObjectId, out: &mut SpreadOut) {
    let payload = vm.heap.header(id).payload as u32;
    let mut cursor = 0u64;
    loop {
        let Some((key, value)) = crate::builtins::collections::keyed::next_entry::<(Value, Value)>(
            vm,
            payload,
            &mut cursor,
        ) else {
            return;
        };
        let pair = crate::vm::array_from_values(vm, &[key, value]);
        vm.root_temp(pair);
        out.push(pair);
    }
}
/// Drains a validated built-in `Map` or `Set` iterator into `out`.
fn drain_collection_iter(vm: &mut Vm, id: ObjectId, is_map: bool, out: &mut SpreadOut) {
    let value = Value::from_object(id);
    loop {
        let step = if is_map {
            crate::builtins::collections::map_iterator_step(vm, value)
        } else {
            crate::builtins::collections::set_iterator_step(vm, value)
        };
        match step {
            Ok(Some(item)) => {
                vm.root_temp(item);
                out.push(item);
            }
            Ok(None) | Err(_) => return,
        }
    }
}
/// Drains a validated built-in array iterator into `out`, advancing it to its end.
fn drain_array_iter(vm: &mut Vm, id: ObjectId, out: &mut SpreadOut) {
    let Some(next) = vm.intrinsics.array_iterator.next else {
        return;
    };
    let (iterator, next) = (Value::from_object(id), Value::from_object(next));
    loop {
        match crate::vm::advance_builtin(vm, host(), iterator, next) {
            Ok(Some(Some(item))) => {
                vm.root_temp(item);
                out.push(item);
            }
            Ok(Some(None)) | Ok(None) | Err(_) => return,
        }
    }
}
/// Whether `value` is a plain intact `Map` or `Set` that can use a register cursor.
fn plain_collection(vm: &mut Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    match vm.heap.kind_of(id) {
        ObjectKind::Set => crate::vm::iter::is_plain_set(vm, id),
        ObjectKind::Map => crate::vm::iter::is_plain_map(vm, id),
        _ => false,
    }
}
const CURSOR_MASK: u32 = 0x0FFF_FFFF;
const WIDE_TAG_SHIFT: u32 = 40;
/// Decodes a tagged register cursor `(tag, index)` where `-1` is `(0, 0)`.
fn decode_tagged_cursor(cursor: Value) -> Option<(u8, u64)> {
    if let Some(int) = cursor.as_i32() {
        let raw = (!int) as u32;
        return (int < 0).then_some(((raw >> 28) as u8, u64::from(raw & CURSOR_MASK)));
    }
    let num = cursor.is_f64().then(|| cursor.as_f64_unchecked())?;
    let wide = (num < 0.0).then(|| (-num) as u64 - 1)?;
    Some((
        (wide >> WIDE_TAG_SHIFT) as u8,
        wide & ((1 << WIDE_TAG_SHIFT) - 1),
    ))
}
/// Encodes a tagged cursor so compiled loops can pass it back as a negative number.
fn encode_tagged_cursor(tag: u8, cursor: u64) -> Value {
    if cursor <= u64::from(CURSOR_MASK) {
        Value::from_i32(!(((u32::from(tag) << 28) | (cursor as u32)) as i32))
    } else {
        Value::from_f64(-(((u64::from(tag) << WIDE_TAG_SHIFT | cursor) + 1) as f64))
    }
}
/// Decodes a tag-0 register cursor, where `-1` names the first entry.
fn decode_plain_cursor(cursor: Value) -> Option<u64> {
    decode_tagged_cursor(cursor).and_then(|(tag, at)| (tag == 0).then_some(at))
}
/// Encodes a tag-0 cursor so compiled loops can pass it back as a negative number.
fn encode_plain_cursor(cursor: u64) -> Value {
    encode_tagged_cursor(0, cursor)
}
/// Steps a plain `Map` cursor into its next `(cursor, key, value)`.
fn step_plain_map_pair(
    vm: &mut Vm,
    cursor: Value,
    map: Value,
) -> Option<Option<(Value, Value, Value)>> {
    let mut at = decode_plain_cursor(cursor)?;
    let id = map.as_object()?;
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Map || !crate::vm::iter::is_plain_map(vm, id) {
        return None;
    }
    let entry =
        crate::builtins::collections::keyed::next_entry::<(Value, Value)>(vm, payload, &mut at);
    Some(entry.map(|(key, value)| (encode_plain_cursor(at), key, value)))
}
/// Whether `source` is a plain intact `Map` or `Set` that can use a register cursor.
#[unsafe(no_mangle)]
pub extern "C" fn h_iter_open_coll(source: u64) -> i32 {
    i32::from(plain_collection(vm(), Value::from_bits(source)))
}
/// Steps a `Map` cursor: writes cursor, key and value to `out`, returning 1, 0 or -1.
#[unsafe(no_mangle)]
pub extern "C" fn h_iter_step_pair(cursor: u64, map: u64, out: u32) -> i32 {
    let step = step_plain_map_pair(vm(), Value::from_bits(cursor), Value::from_bits(map));
    match step {
        Some(Some((next, key, value))) => unsafe {
            poke64(out, next.to_bits());
            poke64(out + 8, key.to_bits());
            poke64(out + 16, value.to_bits());
            1
        },
        Some(None) => 0,
        None => -1,
    }
}
/// Steps a `Set` or `Map` tagged cursor (`entries`, `keys`, `values`), writing cursor and item
/// to `out`, returning 1, 0 or -1.
#[unsafe(no_mangle)]
pub extern "C" fn h_iter_step_set(cursor: u64, set: u64, out: u32) -> i32 {
    let vm = vm();
    let Some((tag, mut at)) = decode_tagged_cursor(Value::from_bits(cursor)) else {
        return -1;
    };
    if tag > 3 {
        return -1;
    }
    let Some(id) = Value::from_bits(set).as_object() else {
        return -1;
    };
    let (kind, payload) = vm.heap.kind_payload_of(id);
    let step = match kind {
        ObjectKind::Set => {
            let entry =
                crate::builtins::collections::keyed::next_entry::<Value>(vm, payload, &mut at);
            match entry {
                Some(v) => {
                    let next = encode_tagged_cursor(tag, at);
                    if !next.is_i32() {
                        return -1;
                    }
                    let item = if tag == 3 {
                        let rests = vm.heap.rests(true);
                        let pair = crate::builtins::make_array(vm, &[v, v]);
                        vm.heap.rests(rests);
                        match pair {
                            Ok(arr) => arr,
                            Err(_) => return -1,
                        }
                    } else {
                        v
                    };
                    Some((next, item))
                }
                None => None,
            }
        }
        ObjectKind::Map => {
            let entry = crate::builtins::collections::keyed::next_entry::<(Value, Value)>(
                vm, payload, &mut at,
            );
            match entry {
                Some((k, v)) => {
                    let next = encode_tagged_cursor(tag, at);
                    if !next.is_i32() {
                        return -1;
                    }
                    let item = match tag {
                        1 => k,
                        2 => v,
                        _ => {
                            let rests = vm.heap.rests(true);
                            let pair = crate::builtins::make_array(vm, &[k, v]);
                            vm.heap.rests(rests);
                            match pair {
                                Ok(arr) => arr,
                                Err(_) => return -1,
                            }
                        }
                    };
                    Some((next, item))
                }
                None => None,
            }
        }
        _ => return -1,
    };
    match step {
        Some((next, value)) => {
            unsafe {
                poke64(out, next.to_bits());
                poke64(out + 8, value.to_bits());
            }
            1
        }
        None => 0,
    }
}
