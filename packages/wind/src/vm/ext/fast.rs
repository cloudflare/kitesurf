// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tier-2 fast paths of `Ext` instructions: one dense jump table of everything that finishes
//! inside the running frame without a root scope. `None` leaves the state untouched for the
//! family helpers in `vm::ext`.

use core::num::NonZeroI32;

use crate::atom::Atom;
use crate::builtins::object::CLOSURE_META_FLAG;
use crate::compiler::bytecode::{
    DEFINE_OWN, ExceptionHandler, ExtOp, HAS_THROUGH_CACHE, IcKind, REGEXP_REPLACE_LIT,
    REGEXP_TEST_LIT, decode_bx,
};
use crate::heap::{
    CompiledHandle, FLAG_CLEAN, FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED,
    ObjectKind,
};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::dispatch_cold::Pin;
use crate::vm::{Vm, iter, keyed, ops, upvalue};

use super::skip_empty_scope_step;

const STEP_TWO: NonZeroI32 = NonZeroI32::new(2).unwrap();

/// Runs the extended instructions that finish without a root scope. Returns the distance to the
/// next instruction, `None` when a family helper has to take over with nothing changed yet.
#[inline(always)]
pub(super) fn fast_step(
    vm: &mut Vm,
    pin: Pin,
    op_byte: u8,
    word: u32,
    payload: u32,
    instr_pc: u32,
) -> Option<i32> {
    let op = crate::vm::decode_extop(op_byte)?;
    match op {
        ExtOp::In => keyed::in_op_in_loop(vm, pin, word, payload).map(NonZeroI32::get),
        ExtOp::DeleteElem => delete_elem_in_loop(vm, pin, word, payload).map(NonZeroI32::get),
        ExtOp::IterStepPair => Some(iter::builtin::step_pair_fast(vm, pin, word, payload).get()),
        ExtOp::UnpackArray => {
            iter::builtin::unpack_array_fast(vm, pin, word, payload).map(NonZeroI32::get)
        }
        ExtOp::IterOpen => {
            iter::builtin::open_array_fast(vm, pin, word, payload).map(NonZeroI32::get)
        }
        ExtOp::IterSkipClose => {
            iter::builtin::skip_close_array_fast(vm, pin, word, payload).map(NonZeroI32::get)
        }
        ExtOp::CopyDataProps => copy_data_props_in_loop(vm, pin, word, payload).then_some(2),
        ExtOp::DefineComputedProp => define_computed_prop_in_loop(vm, pin, payload).then_some(2),
        ExtOp::DefineDataProp => define_data_prop_in_loop(vm, pin, word, payload).then_some(2),
        ExtOp::HasPrivateKey => has_private_key_in_loop(vm, pin, word, payload).then_some(2),
        ExtOp::GetSuperProp => get_super_prop_in_loop(vm, pin, word, payload).map(NonZeroI32::get),
        ExtOp::AppendLocal => {
            let base = vm.top_reg_base();
            append_local_in_loop(vm, base, decode_bx(word) as u8, payload as u8)
                .map(NonZeroI32::get)
        }
        ExtOp::SealTail => {
            vm.heap.strings.seal_tail();
            Some(2)
        }
        ExtOp::AsyncIterOpen => {
            let base = vm.top_reg_base();
            Some(iter::builtin::open_async_iter_fast(vm, base, word, payload).get())
        }
        ExtOp::CloseUpvals => {
            let base = vm.top_reg_base();
            upvalue::close_scope_upvalues(vm, base as u32, decode_bx(word) as u8, payload);
            Some(2)
        }
        ExtOp::NewRegExp => {
            let base = vm.top_reg_base();
            new_regexp_in_loop(vm, base, word, payload).then_some(2)
        }
        ExtOp::FindScope => {
            let base = vm.top_reg_base();
            skip_empty_scope_step(vm, base, word, payload).map(NonZeroI32::get)
        }
        ExtOp::ToAddPrim => {
            let val = pin.reg(usize::from(payload as u8));
            (!val.is_object() && !val.is_symbol()).then_some(2)
        }
        ExtOp::TemplateConcat => {
            let base = vm.top_reg_base();
            iter::short_template(vm, base, payload as u8, (payload >> 8) as u8)
                .and_then(|value| put_reg(vm, base, decode_bx(word) as u8, value))
        }
        ExtOp::AddJoin => {
            let base = vm.top_reg_base();
            iter::short_add_join(vm, base, payload as u8, (payload >> 8) as u8)
                .and_then(|value| put_reg(vm, base, decode_bx(word) as u8, value))
        }
        ExtOp::Throw => throw_in_loop(vm, pin, word, payload, instr_pc).map(NonZeroI32::get),
        ExtOp::DeleteProp => delete_prop_in_loop(vm, pin, word, payload).map(NonZeroI32::get),
        ExtOp::TypeOf => {
            let value = ops::typeof_value(vm, pin.reg(usize::from(payload as u8)));
            pin.set_reg(usize::from(decode_bx(word) as u8), value);
            Some(2)
        }
        ExtOp::GetNewTarget => {
            let value = vm
                .frames
                .last()
                .map_or(Value::UNDEFINED, |frame| vm.new_target_of(frame));
            pin.set_reg(usize::from(decode_bx(word) as u8), value);
            Some(2)
        }
        _ => None,
    }
}

/// Writes a register and reports the two-word instruction length.
#[inline(always)]
fn put_reg(vm: &mut Vm, base: usize, dst: u8, value: Value) -> Option<i32> {
    if let Some(slot) = vm.regs.get_mut(base + usize::from(dst)) {
        *slot = value;
    }
    Some(2)
}

/// Resolves `super.prop` from the running closure's home prototype through `ProtoCache`.
/// Accessors, missing home/prototype, proxies, and exotic targets bail to `cold_step`.
#[inline(never)]
fn get_super_prop_in_loop(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> Option<NonZeroI32> {
    let closure = vm.frames.last()?.closure();
    let home = upvalue::closure_home(vm, closure)?;
    let start = vm.heap.header(home).proto?;
    let atom = *pin
        .body(vm)
        .atoms()
        .get(usize::from((payload >> 8) as u16))?;
    let value = crate::vm::ic::inherited(vm, start, atom);
    if value.is_empty() {
        return None;
    }
    pin.set_reg(usize::from(decode_bx(word) as u8), value);
    Some(STEP_TWO)
}

/// Allocates an array literal directly from `ext_arm!` without entering `vm::ext::exec`.
/// Kept out of line so `run_u32` stays free of stack spills while skipping `fast_step`.
#[inline(never)]
pub(in crate::vm) fn new_array_direct(vm: &mut Vm, pin: Pin, payload: u32) -> Value {
    let first = payload as u8;
    let count = (payload >> 8) as u8;
    #[cfg(not(feature = "gc_zeal"))]
    {
        new_array_fast(vm, pin, first, count)
    }
    #[cfg(feature = "gc_zeal")]
    {
        let _ = pin;
        new_array_slow(vm, first, count)
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn new_array_fast(vm: &mut Vm, pin: Pin, first: u8, count: u8) -> Value {
    let start = usize::from(first);
    let proto = vm.intrinsics.array_proto;
    let elem_raw = if count == 0 {
        0
    } else if count <= 3 {
        let v0 = pin.reg(start);
        let (d0, d1, d2) = match count {
            1 if v0.is_i32() => (v0.as_i32_unchecked(), 0, 0),
            1 if !v0.is_empty() => return vm.heap.alloc_inline_value_array(v0, proto),
            2 => {
                let v1 = pin.reg(start + 1);
                if !v0.is_i32() || !v1.is_i32() {
                    return new_array_slow(vm, first, count);
                }
                (v0.as_i32_unchecked(), v1.as_i32_unchecked(), 0)
            }
            3 => {
                let v1 = pin.reg(start + 1);
                let v2 = pin.reg(start + 2);
                if !v0.is_i32() || !v1.is_i32() || !v2.is_i32() {
                    return new_array_slow(vm, first, count);
                }
                (
                    v0.as_i32_unchecked(),
                    v1.as_i32_unchecked(),
                    v2.as_i32_unchecked(),
                )
            }
            _ => return new_array_slow(vm, first, count),
        };
        vm.heap.alloc_inline_i32_slot(count, d0, d1, d2)
    } else {
        return new_array_slow(vm, first, count);
    };
    vm.heap.alloc_dense_array_cell_raw(elem_raw, proto)
}

#[inline(never)]
fn new_array_slow(vm: &mut Vm, first: u8, count: u8) -> Value {
    let base = vm.top_reg_base();
    iter::array_from_window(vm, base, first, count)
}

/// Allocates a shared constant array directly from `ext_arm!` without entering `ext::exec`.
/// Returns `Value::EMPTY` on fallback so the interpreter delegates to `ext::cold_step`.
#[inline(never)]
pub(in crate::vm) fn new_const_array_fast(vm: &mut Vm, payload: u32) -> Value {
    let Some(chunk) = vm.frames.last().map(|frame| frame.chunk()) else {
        return Value::EMPTY;
    };
    if let Some((owner, elements)) = crate::vm::name_lists::find_const_array(vm, chunk, payload) {
        #[cfg(not(feature = "gc_zeal"))]
        {
            return vm
                .heap
                .alloc_shared_class0(owner, elements, vm.intrinsics.array_proto);
        }
        #[cfg(feature = "gc_zeal")]
        {
            return crate::builtins::shared::alloc_shared_array(vm, owner, elements);
        }
    }
    new_const_array_miss(vm, chunk, payload).unwrap_or(Value::EMPTY)
}

#[cold]
#[inline(never)]
fn new_const_array_miss(vm: &mut Vm, chunk: ChunkId, payload: u32) -> Option<Value> {
    let entry = crate::vm::dispatch_cold::active_chunk_body(vm)
        .const_arrays()
        .get(payload as usize)?;
    if entry.len() > crate::builtins::shared::MAX_SHARED_ELEMENTS_LEN || vm.fuel < 4 {
        return None;
    }
    let kind = entry.to_elements_kind();
    if !crate::vm::name_lists::mark_const_array_seen(vm, chunk, payload) {
        return Some(iter::new_array(vm, kind));
    }
    let owner = crate::builtins::shared::alloc_shared_owner_empty(vm);
    let elements = vm.heap.alloc_elements(kind);
    let mut owner_header = vm.heap.header(owner);
    owner_header.elements = Some(elements);
    vm.heap.set_header(owner, &owner_header);
    let result = crate::builtins::shared::alloc_shared_array(vm, owner, elements);
    crate::vm::name_lists::insert_const_array(vm, chunk, payload, owner, elements);
    Some(result)
}

fn append_local_in_loop(vm: &mut Vm, base: usize, dst: u8, rhs: u8) -> Option<NonZeroI32> {
    let left = vm.regs.get(base + usize::from(dst)).copied()?;
    let right = vm.regs.get(base + usize::from(rhs)).copied()?;
    if let (Some(l), Some(r)) = (left.as_string(), right.as_string()) {
        let out = vm.heap.strings.append_local(l, r).ok()?;
        if out != l {
            vm.regs[base + usize::from(dst)] = Value::from_string(out);
        }
        return Some(STEP_TWO);
    }
    if left.is_i32() && right.is_i32() {
        let sum = i64::from(left.as_i32_unchecked()) + i64::from(right.as_i32_unchecked());
        vm.regs[base + usize::from(dst)] = Value::from_number(sum as f64);
        return Some(STEP_TWO);
    }
    None
}

#[inline(never)]
fn throw_in_loop(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
    instr_pc: u32,
) -> Option<NonZeroI32> {
    if payload != 0 || vm.is_terminated() {
        return None;
    }
    let value = pin.reg(usize::from(decode_bx(word) as u8));
    if value.is_undefined() {
        return None;
    }
    let body = pin.body(vm);
    let mut selected: Option<ExceptionHandler> = None;
    for handler in body.handlers() {
        if instr_pc < handler.try_start || instr_pc >= handler.try_end {
            continue;
        }
        let better = selected.is_none_or(|current| {
            handler.try_start > current.try_start
                || (handler.try_start == current.try_start && handler.try_end < current.try_end)
        });
        if better {
            selected = Some(*handler);
        }
    }
    let handler = selected.filter(|h| !h.is_finally)?;
    if vm.pending_throw.is_some() || vm.pending_error.is_some() || vm.pending_thrown_error.is_some()
    {
        vm.clear_pending();
    }
    pin.set_reg(usize::from(handler.catch_reg), value);
    vm.heap.strings.seal_tail();
    NonZeroI32::new(handler.handler_pc.wrapping_sub(instr_pc) as i32)
}

#[inline(never)]
fn delete_prop_in_loop(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> Option<NonZeroI32> {
    let target = pin.reg(usize::from(payload as u8));
    let id = target.as_object()?;
    let atom = *pin
        .body(vm)
        .atoms()
        .get(usize::from((payload >> 8) as u16))?;
    delete_inline_cached(vm, pin, word, id, atom)
}

#[inline(never)]
fn delete_elem_in_loop(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> Option<NonZeroI32> {
    let target = pin.reg(usize::from(payload as u8));
    let key = pin.reg(usize::from((payload >> 8) as u8));
    let id = target.as_object()?;
    let text = key.as_string()?;
    let atom = vm.heap.strings.key_atom(text)?;
    delete_inline_cached(vm, pin, word, id, atom)
}

#[inline(always)]
fn delete_inline_cached(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    id: ObjectId,
    atom: Atom,
) -> Option<NonZeroI32> {
    if vm.global_object == Some(id) {
        return None;
    }
    let g = id.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(g..)?.first_chunk::<2>()?;
    let word0 = g0[0];
    let shape = ShapeId(word0 as u32);
    let elements = g0[1] as u32;
    let word3 = g1[1];
    let flags = word3 as u16;
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if kind != ObjectKind::Ordinary as u8
        || elements != 0
        || flags & (FLAG_IS_PROTO | FLAG_FROZEN | FLAG_SEALED) != 0
        || !shape.is_dynamic()
    {
        return None;
    }
    let entry = vm.name_lists.find_delete(shape, atom)?;
    let inline_cap = ((word3 >> 24) & 0xFF) as u16;
    if entry.last >= inline_cap {
        return None;
    }
    if flags & FLAG_CLEAN != 0 {
        vm.heap.record_write(id);
    }
    let cell_granules = 2 + usize::from(inline_cap).div_ceil(2);
    let cell = vm.heap.cells.get_mut(g..g + cell_granules)?;
    cell[0][0] = (word0 & !0xFFFF_FFFF) | u64::from(entry.next.0);
    for s in usize::from(entry.offset)..usize::from(entry.last) {
        let next_s = s + 1;
        cell[2 + (s >> 1)][s & 1] = cell[2 + (next_s >> 1)][next_s & 1];
    }
    let last = usize::from(entry.last);
    cell[2 + (last >> 1)][last & 1] = Value::UNDEFINED.to_bits();
    pin.set_reg(usize::from(decode_bx(word) as u8), Value::TRUE);
    Some(STEP_TWO)
}
#[inline(never)]
fn copy_data_props_in_loop(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> bool {
    let bx = decode_bx(word);
    let dst_reg = usize::from(bx as u8);
    let mode = (bx >> 8) as u8;
    let source = pin.reg(usize::from(payload as u8));
    if mode != 0 {
        #[cfg(feature = "gc_zeal")]
        {
            let _ = (dst_reg, source);
            return false;
        }
        #[cfg(not(feature = "gc_zeal"))]
        {
            let Some(class) = crate::heap::SlabClass::from_u8(mode - 1) else {
                return false;
            };
            let result = crate::vm::property::spread::alloc_spread_plain_fast(vm, class, source);
            if result.is_empty() {
                return false;
            }
            pin.set_reg(dst_reg, result);
            return true;
        }
    }
    let dest = pin.reg(dst_reg);
    let Some(dest_id) = dest.as_object() else {
        return false;
    };
    if source.is_nullish() {
        return true;
    }
    let Some(src_id) = source.as_object() else {
        return !source.is_string();
    };
    let excl_reg = (payload >> 8) as u8;
    if excl_reg != 0 {
        let Some(excl_id) = pin.reg(usize::from(excl_reg)).as_object() else {
            return false;
        };
        return crate::vm::property::spread::copy_plain_excluding(
            vm,
            dest_id,
            src_id,
            Some(excl_id),
        );
    }
    crate::vm::property::spread::copy_plain_fast(vm, dest_id, src_id)
}

// Answers `#x in o` directly on a monomorphic private-cache shape hit without root setup.
// Misses, non-objects, polymorphic sites, and re-evaluated classes fall through unchanged.
#[inline(always)]
fn has_private_key_in_loop(vm: &Vm, pin: Pin, word: u32, payload: u32) -> bool {
    if (payload >> 24) as u8 != HAS_THROUGH_CACHE {
        return false;
    }
    let Some(id) = pin.reg(usize::from(payload as u8)).as_object() else {
        return false;
    };
    let cache = *pin.ic_at(vm, (payload >> 8) as u8);
    if cache.private_place().is_none()
        || !matches!(cache.kind(), IcKind::OwnInline | IcKind::OwnOverflow)
        || vm.heap.shape_of(id) != cache.shape
    {
        return false;
    }
    pin.set_reg(usize::from(decode_bx(word) as u8), Value::TRUE);
    true
}

// Defines an inline own data property when the default-flag transition already exists.
// Prototype, exotic, dictionary, duplicate, and overflow cases return false untouched.
#[inline(always)]
fn define_inline_data(vm: &mut Vm, id: ObjectId, atom: Atom, value: Value) -> bool {
    let Some((w0, _, w3)) = vm.heap.array_header_words(id) else {
        return false;
    };
    let plain = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Ordinary.as_u8()) << 16);
    let mask = u64::from(!FLAG_CLEAN) | (0xFF << 16);
    if (w3 & mask) != plain {
        return false;
    }
    let shape = ShapeId(w0 as u32);
    if shape != ShapeId::EMPTY && !shape.is_dynamic() {
        return false;
    }
    let Some(next) = vm
        .heap
        .shapes
        .find_transition(shape, atom, PropertyFlags::DEFAULT)
    else {
        return false;
    };
    let Some(offset) = vm.heap.shapes.shape(next).map(|s| s.last_slot().offset) else {
        return false;
    };
    let cap = ((w3 >> 24) & 0xFF) as u16;
    if offset >= cap {
        return false;
    }
    vm.heap.set_shape(id, next);
    vm.heap.set_inline_value(id, offset as u8, value);
    true
}

// Defines a literal plain own data field inline without entering the cold property family.
// Function-name definitions and private or uncached transitions fall back to `define_data_prop`.
#[inline(never)]
fn define_data_prop_in_loop(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> bool {
    if decode_bx(word) != 0 {
        return false;
    }
    let Some(id) = pin.reg(usize::from(payload as u8)).as_object() else {
        return false;
    };
    let Some(&atom) = pin
        .body(vm)
        .atoms()
        .get(usize::from((payload >> 16) as u16))
    else {
        return false;
    };
    if crate::vm::call_cold::is_user_private(vm, atom) {
        return false;
    }
    let value = pin.reg(usize::from((payload >> 8) as u8));
    define_inline_data(vm, id, atom, value)
}

// Records lazy closure `name`/`length` metadata or defines a plain inline data property.
// Materialized closures, mismatched names, missing transitions, and exotics fall back.
#[inline(never)]
fn define_computed_prop_in_loop(vm: &mut Vm, pin: Pin, payload: u32) -> bool {
    let flags_byte = (payload >> 24) as u8;
    if flags_byte == (DEFINE_OWN | PropertyFlags::CONFIGURABLE.0) {
        let Some(id) = pin.reg(usize::from(payload as u8)).as_object() else {
            return false;
        };
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Closure
            || header.flags & CLOSURE_META_FLAG != 0
            || header.shape != ShapeId::EMPTY
        {
            return false;
        }
        let Some(key_id) = pin.reg(usize::from((payload >> 8) as u8)).as_string() else {
            return false;
        };
        let atom = crate::vm::string_key::string_to_atom(vm, key_id);
        let value = pin.reg(usize::from((payload >> 16) as u8));
        if atom == Atom::NAME {
            let Some(name_id) = value.as_string() else {
                return false;
            };
            let name = crate::vm::string_key::string_to_atom(vm, name_id);
            if !name.is_invalid()
                && upvalue::closure_chunk(header)
                    .and_then(|chunk| vm.chunks.get(chunk))
                    .is_some_and(|entry| entry.property_name() == name)
            {
                return true;
            }
            return upvalue::record_closure_name(vm, id, name);
        }
        if atom == Atom::LENGTH {
            let Some(length) = value.as_i32() else {
                return false;
            };
            return upvalue::closure_chunk(header)
                .and_then(|chunk| vm.chunks.get(chunk))
                .is_some_and(|entry| i32::from(entry.length()) == length);
        }
        return false;
    }
    if flags_byte != 0 && flags_byte != (DEFINE_OWN | PropertyFlags::DEFAULT.0) {
        return false;
    }
    let Some(id) = pin.reg(usize::from(payload as u8)).as_object() else {
        return false;
    };
    let Some(key_id) = pin.reg(usize::from((payload >> 8) as u8)).as_string() else {
        return false;
    };
    let atom = crate::vm::string_key::string_to_atom(vm, key_id);
    let value = pin.reg(usize::from((payload >> 16) as u8));
    define_inline_data(vm, id, atom, value)
}

fn reg_at(vm: &Vm, index: usize) -> Value {
    vm.regs.get(index).copied().unwrap_or(Value::UNDEFINED)
}

#[inline(never)]
fn new_regexp_in_loop(vm: &mut Vm, base: usize, word: u32, payload: u32) -> bool {
    let bx = decode_bx(word);
    let dst = bx as u8;
    let mode = (bx >> 8) as u8;
    let (source, flags_bits) = {
        let Some(chunk) = vm.frames.last().map(|frame| frame.chunk()) else {
            return false;
        };
        let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
            return false;
        };
        let Some(source) = body
            .consts
            .get((payload & 0xFFFF) as usize)
            .and_then(|value| value.as_string())
        else {
            return false;
        };
        (source, (payload >> 16) as u16)
    };
    let dst_index = base + usize::from(dst);
    if mode == 0 {
        let id = crate::builtins::regexp_cache::alloc_regexp(
            vm,
            source,
            flags_bits,
            CompiledHandle::default(),
            vm.intrinsics.regexp_proto,
        );
        if let Some(slot) = vm.regs.get_mut(dst_index) {
            *slot = Value::from_object(id);
        }
        return true;
    }
    if mode == REGEXP_REPLACE_LIT {
        let callee = reg_at(vm, base + usize::from(dst));
        let recv = reg_at(vm, base + usize::from(dst) + 1);
        let repl = reg_at(vm, base + usize::from(dst) + 3);
        let (Some(input), Some(template)) = (recv.as_string(), repl.as_string()) else {
            return false;
        };
        if !crate::vm::call::is_string_replace(vm, callee) {
            return false;
        }
        let result = crate::builtins::regexp::replace_literal_direct(
            vm, source, flags_bits, input, template,
        );
        if result.is_empty() {
            return false;
        }
        if let Some(slot) = vm.regs.get_mut(dst_index) {
            *slot = result;
        }
        return true;
    }
    if mode == REGEXP_TEST_LIT {
        let arg = reg_at(vm, base + usize::from(dst) + 2);
        let Some(input) = arg.as_string() else {
            return false;
        };
        let result = crate::builtins::regexp::test_literal_direct(vm, source, flags_bits, input);
        if result.is_empty() {
            return false;
        }
        if let Some(slot) = vm.regs.get_mut(dst_index) {
            *slot = result;
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn bit_not_fast_and_fallback_values() {
        let source = r#"
            function bnot(v) { return ~v; }
            var vals = [
                0, -1, 42, -2147483648, -0, 1.5, -1.9, NaN, Infinity, -Infinity,
                2147483648, 4294967296, "42", "", "abc", true, false, null, undefined,
                { valueOf() { return 7; } }
            ];
            var r1 = vals.map(bnot).join(",");
            var r2 = [
                ~0n, ~1n, ~(-1n), ~123456789012345678901234567890n,
                bnot({ valueOf() { return 5n; } })
            ].map(String).join(",");
            var symErr = "";
            try { bnot(Symbol("s")); } catch (e) { symErr = e.name; }
            var throwErr = "";
            try { bnot({ valueOf() { throw new RangeError("boom"); } }); }
            catch (e) { throwErr = e.name + ":" + e.message; }
            [r1, r2, symErr, throwErr].join("|")
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("bit_not"),
            "-1,0,-43,2147483647,-1,-2,0,-1,-1,-1,2147483647,-1,-43,-1,-1,-2,-1,-1,-1,-8\
             |-1,-2,0,-123456789012345678901234567891,-6|TypeError|RangeError:boom"
        );
    }

    #[test]
    fn new_regexp_in_loop_and_non_global_last_index() {
        let source = r#"(() => {
            let prev = null;
            const seen = [];
            for (let i = 0; i < 3; i++) {
                const r = /a/g;
                seen.push(r.lastIndex);
                r.lastIndex = i + 5;
                if (i > 0) seen.push(r === prev);
                prev = r;
            }
            const flags = [/a/, /a/d, /a/g, /a/i, /a/m, /a/s, /a/u, /a/v, /a/y, /a/dgimsuy]
                .map((r) => r.flags)
                .join(",");
            let badFlag = "";
            try { new RegExp("a", "x"); } catch (e) { badFlag = e.name; }
            const emptyFlags = new RegExp("a", "").flags;
            const ng = /^[a-z]+\d$/;
            const liOut = [];
            for (const v of [NaN, Infinity, -5, 1e30, 0]) {
                ng.lastIndex = v;
                liOut.push(ng.test("hello5") + ":" + Object.is(ng.lastIndex, v));
            }
            return [seen.join(","), flags, badFlag, emptyFlags, liOut.join(",")].join(" | ");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("new_regexp_in_loop"),
            "0,0,false,0,false | ,d,g,i,m,s,u,v,y,dgimsuy | SyntaxError |  | \
             true:true,true:true,true:true,true:true,true:true"
        );
    }

    #[test]
    fn throw_in_loop_and_fallbacks() {
        let source = r#"(() => {
            const out = [];
            for (const v of [1, "a", true, null, NaN]) {
                try { throw v; } catch (e) { out.push(Object.is(e, v)); }
            }
            try { throw undefined; } catch (e) { out.push(e === undefined); }
            let sum = 0;
            for (let i = 0; i < 10; i++) { try { throw i; } catch (e) { sum += e; } }
            out.push(sum);
            const fin = [];
            try { try { throw 7; } finally { fin.push("f1"); } } catch (e) { fin.push(e); }
            try { try { throw 1; } finally { throw 2; } } catch (e) { fin.push(e); }
            try { try { throw 3; } catch (e) { throw e + 10; } } catch (e) { fin.push(e); }
            const cross = () => { throw "out"; };
            try { cross(); } catch (e) { fin.push(e); }
            let known = "";
            try { const c = 1; c = 2; } catch (e) { known += e.name; }
            try { (() => { let x = y; let y = 1; return x; })(); }
            catch (e) { known += ":" + e.name; }
            const sentinel = { tag: 1 };
            try { String({ toString() { throw sentinel; } }); } catch (e) {}
            try { throw 42; } catch (e) {}
            let after = "";
            try { Object.keys(null); } catch (e) { after = e.name + ":" + (e !== sentinel); }
            return [out.join(","), fin.join(","), known, after].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("throw_in_loop"),
            "true,true,true,true,true,true,45|f1,7,2,13,out|TypeError:ReferenceError|TypeError:true"
        );
    }

    #[test]
    fn delete_prop_in_loop_and_fallbacks() {
        let source = r#"(() => {
            let firstSum = 0, midSum = 0, lastSum = 0, onlyOk = true, missOk = true;
            for (let i = 0; i < 6; i++) {
                const o1 = { a: 1, b: 2 + i };
                const d1 = delete o1.a;
                firstSum += (d1 ? o1.b : -1) + (Object.keys(o1).join("") === "b" ? 0 : 1000);
                const o2 = { a: 1, b: 2, c: 3, d: 4 };
                const d2 = delete o2.b;
                midSum += (d2 ? o2.a + o2.c + o2.d : -1)
                    + (Object.keys(o2).join("") === "acd" ? 0 : 1000);
                const o3 = { a: 5, b: 6 };
                const d3 = delete o3.b;
                lastSum += (d3 ? o3.a : -1) + (Object.keys(o3).join("") === "a" ? 0 : 1000);
                const o4 = { a: 9 };
                onlyOk = onlyOk && delete o4.a && !("a" in o4) && Object.keys(o4).length === 0;
                const o5 = { a: 1, b: 2 };
                missOk = missOk && delete o5.z && o5.a === 1 && o5.b === 2;
            }
            const big = { p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8, p9: 9 };
            const bigRes = delete big.p0 && delete big.p9 && big.p1 === 1 && big.p8 === 8
                && !("p0" in big);
            const withElem = { a: 1, b: 2 };
            withElem[0] = 99;
            const elemRes = delete withElem.a && withElem.b === 2 && withElem[0] === 99;
            const proto = { a: 10, b: 20 };
            const child = Object.create(proto);
            const readChild = (x) => x.a;
            const beforeProto = readChild(child) + readChild(child);
            delete proto.a;
            const afterProto = readChild(child);
            const nc = {};
            Object.defineProperty(nc, "a", { value: 7, configurable: false, writable: true });
            const sloppyNc = delete nc.a;
            let strictNc = "";
            try { (function() { "use strict"; delete nc.a; })(); } catch (e) { strictNc = e.name; }
            const roProto = {};
            Object.defineProperty(roProto, "a", { value: 3, writable: false, configurable: true });
            const roChild = Object.create(roProto);
            const roBefore = roChild.a;
            const roDel = delete roProto.a;
            const roAfter = roChild.a;
            const acc = { get a() { return 5; }, b: 2 };
            const accDel = delete acc.a && !("a" in acc) && acc.b === 2;
            const sealed = Object.seal({ a: 1, b: 2 });
            const frozen = Object.freeze({ a: 1, b: 2 });
            const sf = [delete sealed.a, delete frozen.a, sealed.a, frozen.a].join(",");
            globalThis.delGlob = 123;
            const gDel = delete globalThis.delGlob && typeof delGlob === "undefined";
            return [
                firstSum, midSum, lastSum, onlyOk, missOk, bigRes, elemRes,
                beforeProto + ":" + afterProto, sloppyNc + ":" + strictNc + ":" + nc.a,
                roBefore + ":" + roDel + ":" + roAfter, accDel, sf, gDel
            ].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("delete_prop_in_loop"),
            "27|48|30|true|true|true|true|20:undefined|false:TypeError:7|3:true:undefined\
             |true|false,false,1,1|true"
        );
    }

    #[test]
    fn delete_prop_in_loop_marks_old_object_before_young_gc() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var oldObj = { a: 1, b: { tag: 9 } };
                 function dropA(o) { return delete o.a; }
                 dropA({ a: 1, b: 2 });",
            )
            .expect("setup");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        let result = engine
            .eval_script(
                "String(dropA(oldObj)) + ':' + String('a' in oldObj) + ':' + String(oldObj.b.tag)",
            )
            .expect("delete old");
        assert_eq!(result, "true:false:9");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        let after_gc = engine
            .eval_script("String(oldObj.b.tag)")
            .expect("after gc");
        assert_eq!(after_gc, "9");
    }

    #[test]
    fn new_array_in_loop_fast_and_fallback_paths() {
        let source = r#"(() => {
            const x = 7, a = 1, b = 2, c = 3, d = 4;
            const s = "hi", o = { k: 9 }, u = undefined, nz = -0;
            const e0 = [];
            e0.push(5);
            const i1 = [x];
            const v1s = [s];
            const v1o = [o];
            const v1u = [u];
            const v1nz = [nz];
            const h1 = [,];
            const i2 = [a, b];
            const m2s = [a, "x"];
            const m2nz = [a, nz];
            const m2f = [a, 1.5];
            const h2 = [, a];
            const i3 = [a, b, c];
            i3[1] = 99;
            i3.push(40);
            const m3s = [a, b, "z"];
            const m3nz = [a, nz, c];
            const h3 = [a, , c];
            const i4 = [a, b, c, d];
            const wrap = ((...args) => args.join(","))(x, ...[a, b]);
            return [
                Array.isArray(e0) + ":" + e0.join(","),
                i1.length + ":" + i1[0],
                v1s[0] + ":" + v1o[0].k + ":" + (v1u[0] === undefined) + ":"
                + Object.is(v1nz[0], -0),
                (0 in h1) + ":" + h1.length,
                i2.join(",") + ":" + m2s.join(",") + ":" + Object.is(m2nz[1], -0) + ":" + m2f[1],
                (0 in h2) + ":" + h2[1],
                i3.join(",") + ":" + m3s.join(",") + ":" + Object.is(m3nz[1], -0) + ":" + (1 in h3),
                i4.join(","),
                wrap
            ].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("new_array_in_loop"),
            "true:5|1:7|hi:9:true:true|false:1|1,2:1,x:true:1.5|false:1|1,99,3,40:1,2,z:true:false\
             |1,2,3,4|7,1,2"
        );
    }

    #[test]
    fn new_array_in_loop_reuses_slots_across_gc_and_has_values() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var keepVals = [];
                 for (var i = 0; i < 64; i++) {
                     var tmp = [{ v: i }];
                     if (i === 0) keepVals.push(tmp);
                 }",
            )
            .expect("inline value burst");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine
            .eval_script(
                "var keepInts = [];
                 for (var i = 0; i < 64; i++) {
                     var arr = [i, i + 1, i + 2];
                     if (i === 63) keepInts.push(arr);
                 }",
            )
            .expect("inline i32 reuse");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine
            .eval_script(
                "var keepReused = [];
                 for (var i = 0; i < 64; i++) {
                     var box = { v: i + 100 };
                     keepReused.push([box]);
                 }",
            )
            .expect("inline value reuse");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        let result = engine
            .eval_script(
                "keepVals[0][0].v + ':' + keepInts[0].join(',') + ':' \
                 + keepReused[0][0].v + ':' + keepReused[63][0].v",
            )
            .expect("after gc");
        assert_eq!(result, "0:63,64,65:100:163");
        assert_eq!(engine.realm_mut().vm.heap.miscounted(), []);
    }

    #[test]
    fn super_prop_in_loop_fast_path_invalidation_and_bailouts() {
        let source = r#"
            class Base {
                constructor(id) { this.id = id; }
                add(x) { return this.id + x; }
                static make() { return 10; }
            }
            Base.prototype.val = 10;
            class Sub extends Base {
                add(x) { return super.add(x) * 2; }
                getVal() { return super.val; }
                getMissing() { return super.missing; }
                getArrow() { return (() => super.val)(); }
                static make() { return super.make() + 1; }
            }
            const s = new Sub(3);
            const out = [];
            let sum = 0;
            for (let i = 0; i < 4; i++) sum += s.add(i);
            out.push(sum, s.getVal(), s.getMissing(), s.getArrow(), Sub.make());
            Base.prototype.missing = 42;
            Base.prototype.val = 20;
            out.push(s.getVal(), s.getMissing());
            delete Base.prototype.val;
            out.push(String(s.getVal()));
            Object.defineProperty(Base.prototype, "val", {
                get() { return this.id * 10; },
                configurable: true,
            });
            out.push(s.getVal());
            const log = [];
            const px = new Proxy({ val: 77 }, {
                get(t, k, r) { log.push(String(k) + ":" + (r === s)); return t[k]; },
            });
            Object.setPrototypeOf(Sub.prototype, px);
            out.push(s.getVal(), log.join(","));
            Object.setPrototypeOf(Sub.prototype, null);
            try { s.getVal(); out.push("no"); } catch (e) { out.push(e.name); }
            out.join("|")
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("super_prop"),
            "36|10||10|11|20|42|undefined|30|77|val:true|TypeError"
        );
    }

    #[test]
    fn get_new_target_fast_path_covers_all_call_forms() {
        let source = r#"(() => {
            function Plain() { return new.target; }
            class Base {
                constructor() {
                    this.nt = new.target;
                    this.arrow = (() => new.target)();
                }
            }
            class Sub extends Base {
                constructor() {
                    super();
                    this.subNt = new.target;
                }
            }
            function Other() {}
            const BoundBase = Base.bind(null);
            const BoundPlain = Plain.bind(null);
            const p = new Plain();
            const b = new Base();
            const s = new Sub();
            const r = Reflect.construct(Base, [], Other);
            const bb = new BoundBase();
            const rb = Reflect.construct(BoundBase, [], Other);
            const bp = new BoundPlain();
            let loopOk = true;
            for (let i = 0; i < 8; i++) {
                if (new Base().nt !== Base) loopOk = false;
            }
            return [
                Plain() === undefined,
                Plain.call({}) === undefined,
                p === Plain,
                b.nt === Base,
                b.arrow === Base,
                s.nt === Sub,
                s.arrow === Sub,
                s.subNt === Sub,
                r.nt === Other,
                r.arrow === Other,
                Object.getPrototypeOf(r) === Other.prototype,
                bb.nt === Base,
                rb.nt === Other,
                bp === Plain,
                BoundPlain() === undefined,
                loopOk,
            ].join(",");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("get_new_target"),
            "true,true,true,true,true,true,true,true,true,true,true,true,true,true,true,true"
        );
    }

    #[test]
    fn tier1_new_closure_fast_eviction_and_cloned_vm() {
        use alloc::vec::Vec;
        use std::sync::{Arc, Mutex};

        use crate::host::CodeStore;

        #[derive(Default)]
        struct MemCodeStore(Mutex<Vec<Vec<u8>>>);

        impl CodeStore for MemCodeStore {
            fn min_bytes(&self) -> usize {
                1
            }

            fn put(&self, bytes: &[u8]) -> Option<u32> {
                let mut entries = self.0.lock().expect("entries");
                entries.push(bytes.to_vec());
                Some(entries.len() as u32 - 1)
            }

            fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
                let entries = self.0.lock().expect("entries");
                let Some(bytes) = entries.get(key as usize) else {
                    return false;
                };
                let Some(slice) = bytes.get(offset..offset.saturating_add(len)) else {
                    return false;
                };
                out.clear();
                out.extend_from_slice(slice);
                true
            }

            fn release(&self, key: u32, _len: usize) {
                let mut entries = self.0.lock().expect("entries");
                if let Some(entry) = entries.get_mut(key as usize) {
                    entry.clear();
                }
            }
        }

        let store = Arc::new(MemCodeStore::default());
        let mut engine = crate::Engine::new().expect("engine");
        let shared: Arc<dyn CodeStore + Send + Sync> = store.clone();
        engine.realm_mut().vm.set_code_store(shared);
        engine
            .eval_script(
                r#"
                function make(a) { return () => a + 1; }
                function makeMany(a, b) {
                    let c = a + b, d = a - b, e = a * 2, f = b * 2;
                    const obj = {
                        unused() { return a; },
                        used() { return a + b; },
                    };
                    return {
                        zero: () => 7,
                        one: () => a,
                        two: () => a + b,
                        six: () => a + b + c + d + e + f,
                        used: obj.used(),
                        unused: typeof obj.unused,
                    };
                }
                class Base {
                    constructor(v) { this.v = v; }
                    m(x) { return this.v + x; }
                }
                class Sub extends Base {
                    arrow() { return () => super.m(5); }
                }
                function* g(x) { yield x; }
                "#,
            )
            .expect("setup");
        assert_eq!(
            engine
                .eval_script("globalThis.first = make(10); first()")
                .expect("first"),
            "11"
        );
        let first_id = {
            let vm = &mut engine.realm_mut().vm;
            let atom = vm.intern("first");
            vm.global_binding(atom)
                .expect("first binding")
                .value
                .as_object()
                .expect("first closure")
        };
        let child_chunk = {
            let vm = &engine.realm().vm;
            crate::vm::call::closure_parts(vm, first_id)
                .expect("first parts")
                .1
        };
        assert!(
            engine
                .realm_mut()
                .vm
                .evict_chunk(child_chunk, store.as_ref())
                .expect("evict")
        );
        assert!(matches!(
            engine
                .realm()
                .vm
                .chunks
                .get(child_chunk)
                .map(|c| &c.storage),
            Some(crate::compiler::bytecode::ChunkStorage::Swapped(_))
        ));
        assert_eq!(engine.eval_script("make(20)()").expect("reload"), "21");
        assert!(matches!(
            engine
                .realm()
                .vm
                .chunks
                .get(child_chunk)
                .map(|c| &c.storage),
            Some(crate::compiler::bytecode::ChunkStorage::Resident(_))
        ));

        let mut cloned = engine.realm().vm.clone();
        let make_value = {
            let atom = cloned.intern("make");
            cloned.global_binding(atom).expect("make binding").value
        };
        let closure = cloned
            .call_value(
                make_value,
                crate::value::Value::UNDEFINED,
                &[crate::value::Value::from_i32(30)],
                &mut crate::DefaultHost,
            )
            .expect("cloned make");
        let result = cloned
            .call_value(
                closure,
                crate::value::Value::UNDEFINED,
                &[],
                &mut crate::DefaultHost,
            )
            .expect("cloned call");
        assert_eq!(result.as_i32(), Some(31));

        assert_eq!(
            engine
                .eval_script(
                    "globalThis.many = makeMany(3, 4); \
                     [many.zero(), many.one(), many.two(), many.six(), \
                      many.used, many.unused].join(',')",
                )
                .expect("many"),
            "7,3,7,27,7,function"
        );
        assert_eq!(
            engine
                .eval_script("globalThis.subArrow = new Sub(10).arrow(); subArrow()")
                .expect("super arrow"),
            "15"
        );
        assert_eq!(
            engine.eval_script("g(7).next().value").expect("generator"),
            "7"
        );
        {
            let vm = &mut engine.realm_mut().vm;
            vm.collect_garbage(&mut crate::DefaultHost);
            vm.heap.complete_sweep();
            assert!(vm.heap.miscounted().is_empty());
        }
        assert_eq!(
            engine
                .eval_script(
                    "[many.zero(), many.one(), many.two(), many.six(), \
                      many.used, many.unused].join(',')",
                )
                .expect("many after gc"),
            "7,3,7,27,7,function"
        );
        assert_eq!(
            engine.eval_script("subArrow()").expect("super after gc"),
            "15"
        );
        assert_eq!(
            engine
                .eval_script("g(7).next().value")
                .expect("generator after gc"),
            "7"
        );
        assert_eq!(engine.eval_script("first()").expect("first after gc"), "11");
        assert_eq!(
            engine.eval_script("make(20)()").expect("make after gc"),
            "21"
        );
    }

    #[test]
    fn tier1_new_const_array_and_new_array_fast_and_fallback() {
        use alloc::format;
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r#"
                function constStrings() { return ["sun", "mon", "tue", "wed", "thu"]; }
                function constInts() { return [10, 20, 30, 40]; }
                function constFloats() { return [1.5, 2.5, 3.5, 4.5]; }
                function constMixed() { return [null, true, "x", 4, 1.5]; }
                function dynamicArrays(n, s, obj) {
                    return {
                        len0: [],
                        oneI32: [n],
                        oneString: [s],
                        oneObj: [obj],
                        twoI32: [n, n + 1],
                        twoMixed: [n, s],
                        threeI32: [n, n + 1, n + 2],
                        threeMixed: [n, n + 1, obj],
                        sixMixed: [n, s, obj, n + 1, true, null],
                        sparse: [n, , n + 2],
                    };
                }
                function describeArrays(a) {
                    const sp = a.sparse;
                    return [
                        a.len0.length,
                        a.oneI32.length + ":" + a.oneI32[0],
                        a.oneString.length + ":" + a.oneString[0],
                        a.oneObj.length + ":" + a.oneObj[0].k,
                        a.twoI32.length + ":" + a.twoI32.join(","),
                        a.twoMixed.length + ":" + a.twoMixed.join(","),
                        a.threeI32.length + ":" + a.threeI32.join(","),
                        a.threeMixed.length + ":" + a.threeMixed[0] + "," +
                            a.threeMixed[1] + "," + a.threeMixed[2].k,
                        a.sixMixed.length + ":" + a.sixMixed[0] + "," +
                            a.sixMixed[1] + "," + a.sixMixed[2].k + "," +
                            a.sixMixed[3] + "," + a.sixMixed[4] + "," +
                            a.sixMixed[5],
                        sp.length + ":" + (0 in sp) + "," + (1 in sp) + "," +
                            (2 in sp) + ":" + sp[0] + "," + sp[2],
                    ].join("|");
                }
                "#,
            )
            .expect("setup");
        assert_eq!(
            engine
                .eval_script(
                    r#"(() => {
                        const a = constStrings();
                        a[0] = "changed";
                        a.push("extra");
                        const mixed = constMixed();
                        return [
                            constStrings().join(","),
                            a.join(","),
                            constInts().join(","),
                            constFloats().join(","),
                            mixed.length,
                            mixed[0] === null,
                            mixed[1] === true,
                            mixed[2],
                            mixed[3],
                            mixed[4],
                        ].join("|");
                    })()"#,
                )
                .expect("const before gc"),
            "sun,mon,tue,wed,thu|changed,mon,tue,wed,thu,extra|10,20,30,40\
             |1.5,2.5,3.5,4.5|5|true|true|x|4|1.5"
        );
        {
            let vm = &mut engine.realm_mut().vm;
            vm.collect_garbage(&mut crate::DefaultHost);
            vm.heap.complete_sweep();
            assert!(vm.heap.miscounted().is_empty());
        }
        assert_eq!(
            engine
                .eval_script(
                    r#"(() => {
                        const mixed = constMixed();
                        return [
                            constStrings().join(","),
                            constInts().join(","),
                            constFloats().join(","),
                            mixed.length,
                            mixed[0] === null,
                            mixed[1] === true,
                            mixed[2],
                            mixed[3],
                            mixed[4],
                        ].join("|");
                    })()"#,
                )
                .expect("const after gc"),
            "sun,mon,tue,wed,thu|10,20,30,40|1.5,2.5,3.5,4.5\
             |5|true|true|x|4|1.5"
        );
        for i in 0..4 {
            let next = i + 1;
            let next2 = i + 2;
            let expected = format!(
                "0|1:{i}|1:s{i}|1:{i}|2:{i},{next}|2:{i},s{i}\
                 |3:{i},{next},{next2}|3:{i},{next},{i}\
                 |6:{i},s{i},{i},{next},true,null\
                 |3:true,false,true:{i},{next2}"
            );
            engine
                .eval_script(&format!(
                    "globalThis.keepDyn = dynamicArrays({i}, 's{i}', {{ k: {i} }}); 0"
                ))
                .expect("dynamic");
            assert_eq!(
                engine
                    .eval_script("describeArrays(keepDyn)")
                    .expect("dynamic describe"),
                expected
            );
            {
                let vm = &mut engine.realm_mut().vm;
                vm.collect_garbage(&mut crate::DefaultHost);
                vm.heap.complete_sweep();
                assert!(vm.heap.miscounted().is_empty());
            }
            assert_eq!(
                engine
                    .eval_script("describeArrays(keepDyn)")
                    .expect("dynamic after gc"),
                expected
            );
        }
    }

    #[test]
    fn has_private_key_fast_path_hits_misses_re_eval_and_errors() {
        let source = r##"(() => {
            class Priv {
                #a = 1;
                static has(o) { return #a in o; }
                static hasEval(o) { return eval("#a in o"); }
            }
            class Other { #a = 2; }
            class Big {
                #f0 = 0; #f1 = 1; #f2 = 2; #f3 = 3; #f4 = 4; #f5 = 5;
                #f6 = 6; #f7 = 7; #f8 = 8; #f9 = 9; #f10 = 10; #f11 = 11;
                static has(o) { return #f11 in o; }
            }
            class Sub extends Priv { extra = 1; }
            const p = new Priv();
            const b = new Big();
            let loopOk = true;
            for (let i = 0; i < 16; i++) {
                if (!Priv.has(p)) loopOk = false;
                if (!Big.has(b)) loopOk = false;
            }
            const misses = [
                Priv.has({}),
                Priv.has(Object.create(null)),
                Priv.has(new Other()),
                Priv.has(new Proxy(p, {})),
            ].join(",");
            const sub = new Sub();
            let polyOk = true;
            for (let i = 0; i < 16; i++) {
                if (!Priv.has(p) || !Priv.has(sub)) polyOk = false;
            }
            const throws = [null, undefined, 1, "x", true, Symbol()].map((v) => {
                try { Priv.has(v); return "none"; }
                catch (e) { return e instanceof TypeError ? "TypeError" : e.name; }
            }).join(",");
            const evalRes = [Priv.hasEval(p), Priv.hasEval({})].join(",");
            const make = () => class {
                #k = 1;
                static has(o) { return #k in o; }
            };
            const A = make(), a = new A();
            let warm = true;
            for (let i = 0; i < 16; i++) if (!A.has(a)) warm = false;
            const B = make(), b2 = new B();
            const reeval = [A.has(a), A.has(b2), B.has(a), B.has(b2)].join(",");
            return [loopOk, misses, polyOk, throws, evalRes, warm, reeval].join("|");
        })()"##;
        assert_eq!(
            crate::eval_fresh(source).expect("has_private_key_in_loop"),
            "true|false,false,false,false|true|\
             TypeError,TypeError,TypeError,TypeError,TypeError,TypeError|true,false|true|\
             true,false,false,true"
        );
    }

    #[test]
    fn define_computed_and_data_prop_fast_paths_and_fallbacks() {
        let source = r#"(() => {
            class Arrow {
                n = 0;
                click = () => this.n;
                fn = function () { return this.n; };
            }
            let arrowOk = true;
            for (let i = 0; i < 16; i++) {
                const a = new Arrow(), b = new Arrow();
                if (a.click.name !== "click" || a.fn.name !== "fn") arrowOk = false;
                const d = Object.getOwnPropertyDescriptor(a.click, "name");
                if (!(d.value === "click" && d.writable === false
                    && d.enumerable === false && d.configurable === true)) arrowOk = false;
                if (a.click === b.click) arrowOk = false;
                a.n = 7;
                if (a.click() !== 7 || b.click() !== 0) arrowOk = false;
            }
            const make = (k) => class { [k] = () => k; };
            const A = make("alpha"), B = make("beta");
            for (let i = 0; i < 8; i++) new A();
            const bInst = new B();
            const aInst = new A();
            const computed = [
                aInst.alpha.name, bInst.beta.name, aInst.alpha(), bInst.beta()
            ].join(",");
            const sym = Symbol("s");
            class Sym { [sym] = () => 1; }
            const symName = new Sym()[sym].name;
            const k = "x";
            let threw = false;
            class P { [k] = 42; }
            Object.defineProperty(P.prototype, "x", { set() { threw = true; } });
            const p = new P();
            const protoSetter = [
                p.x, threw, Object.prototype.hasOwnProperty.call(p, "x")
            ].join(",");
            const k0 = "0";
            class ArrKey { [k0] = 7; }
            const arrKey = new ArrKey();
            const indexKey = [arrKey[0], Object.keys(arrKey).join()].join(":");
            let frozenData = "", frozenComp = "";
            class FrozenBase { constructor() { return Object.freeze({}); } }
            class FrozenData extends FrozenBase { x = 1; }
            class FrozenComp extends FrozenBase { [k] = 1; }
            try { new FrozenData(); } catch (e) { frozenData = e.name; }
            try { new FrozenComp(); } catch (e) { frozenComp = e.name; }
            let nonExt = "";
            class NonExtBase { constructor() { return Object.preventExtensions({}); } }
            class NonExt extends NonExtBase { [k] = 1; }
            try { new NonExt(); } catch (e) { nonExt = e.name; }
            class Overflow {
                a = 1; b = 2; c = 3; d = 4; e = 5; f = 6; g = 7; h = 8;
                i = 9; j = 10; kk = 11; l = 12;
            }
            const ov = new Overflow();
            const overflow = [
                ov.a, ov.b, ov.c, ov.d, ov.e, ov.f, ov.g, ov.h, ov.i, ov.j, ov.kk, ov.l
            ].join(",");
            class Methods {
                m() { return 1; }
                m() { return 2; }
                static s() { return 3; }
            }
            const md = Object.getOwnPropertyDescriptor(Methods.prototype, "m");
            const sd = Object.getOwnPropertyDescriptor(Methods, "s");
            const methodFlags = [md.writable, md.enumerable, md.configurable].join(",");
            const methodResult = [
                Methods.prototype.m(), Methods.s(),
                sd.writable, sd.enumerable, sd.configurable
            ].join(",");
            return [
                arrowOk, computed, symName, protoSetter, indexKey, frozenData,
                frozenComp, nonExt, overflow, methodFlags, methodResult
            ].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("define_computed_and_data_prop"),
            "true|alpha,beta,alpha,beta|[s]|42,false,true|7:0|TypeError|TypeError|\
             TypeError|1,2,3,4,5,6,7,8,9,10,11,12|true,false,true|2,3,true,false,true"
        );

        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "function addField(o, k, v) { return { ...o, [k]: v }; }
                 var k = \"tag\";
                 var old = {};
                 var youngObj = null;
                 class Base { constructor() { return old; } }
                 class C extends Base { [k] = youngObj; }
                 addField({}, k, 0); 0",
            )
            .expect("gc setup");
        assert_eq!(
            engine
                .eval_script("addField({}, 'other', 5).other")
                .expect("addField"),
            "5"
        );
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        assert_eq!(
            engine
                .eval_script(
                    "youngObj = { n: 42 }; var inst = new C(); \
                     String(inst === old) + ':' + old.tag.n"
                )
                .expect("define on tenured"),
            "true:42"
        );
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        assert_eq!(
            engine.eval_script("old.tag.n").expect("young survival"),
            "42"
        );
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        assert_eq!(
            engine.eval_script("old.tag.n").expect("full survival"),
            "42"
        );
        assert!(engine.realm().vm.heap.miscounted().is_empty());
    }

    #[test]
    fn new_target_of_derived_chain_and_reflect_construct() {
        let source = r#"(() => {
            class A { constructor() { this.a = new.target; } }
            class B extends A {}
            class C extends B { constructor() { super(); this.c = new.target; } }
            function Other() {}
            const a = new A(), b = new B(), c = new C();
            const rc = Reflect.construct(C, [], Other);
            const rb = Reflect.construct(B, [], Other);
            class Ret {
                constructor() { this.nt = new.target; return { custom: new.target }; }
            }
            class SubRet extends Ret { constructor() { super(); } }
            const sr = new SubRet();
            return [
                a.a === A,
                b.a === B,
                c.a === C,
                c.c === C,
                rc.a === Other,
                rc.c === Other,
                Object.getPrototypeOf(rc) === Other.prototype,
                rb.a === Other,
                Object.getPrototypeOf(rb) === Other.prototype,
                sr.custom === SubRet,
            ].join(",");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("new_target_of"),
            "true,true,true,true,true,true,true,true,true,true"
        );
    }
}
