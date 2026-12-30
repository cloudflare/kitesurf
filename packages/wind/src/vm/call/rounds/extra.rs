// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::builtins::charge_dense_growth;
use crate::builtins::collections::keyed;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::compiler::bytecode::{Entry, WIDE_SLOT_BASE};
use crate::heap::{ElementsKind, Heap, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::call::callback::constant_receiver;
use crate::vm::call::start::find_plain;
use crate::vm::frame::MAX_CALL_DEPTH;
use crate::vm::packed::Packed;
use crate::vm::{CallOutcome, Vm, plain_object};

use super::super::fail_call;
use super::{
    ELEMENT, END, METHOD, POSITION, SOURCE, STATE, Method, charge_round, complete,
    enter_fast_round, finish_array_from_store, finish_step_test, next, pack_params_epoch,
    pack_state, state, write_argc_of, write_args, write_indexed_args,
};

const ARRAY_FROM_EPOCH_MASK: u64 = (1u64 << 47) - 1;

pub(super) enum EntryStart {
    Empty,
    Fallback,
    Run(Value, Value, Value, Value),
}

#[inline(never)]
pub(super) fn start_entries(
    vm: &mut Vm,
    method: Method,
    object: ObjectId,
    write_argc: usize,
    slow_only: bool,
) -> EntryStart {
    let entries = method == Method::FOR_EACH_ENTRY;
    let kind = if entries {
        ObjectKind::Map
    } else {
        ObjectKind::Set
    };
    let (found_kind, payload) = vm.heap.kind_payload_of(object);
    if found_kind != kind {
        return EntryStart::Fallback;
    }
    if payload == 0 {
        return EntryStart::Empty;
    }
    let empty = if entries {
        match vm.heap.maps.slot_mut(payload) {
            Some(t) if !t.is_empty() => {
                t.mark_iterated();
                false
            }
            _ => true,
        }
    } else {
        match vm.heap.sets.slot_mut(payload) {
            Some(t) if !t.is_empty() => {
                t.mark_iterated();
                false
            }
            _ => true,
        }
    };
    if empty {
        return EntryStart::Empty;
    }
    EntryStart::Run(
        pack_state(method, 0, write_argc, slow_only),
        Value::from_bits(0),
        Value::UNDEFINED,
        Value::from_bits(u64::from(payload)),
    )
}

#[inline(always)]
pub(super) fn go_on_elem(
    vm: &mut Vm,
    window: usize,
    source: Value,
    packed: u64,
    index: u32,
) -> Option<Value> {
    if packed & super::FLAG_ARRAY_FROM != 0 {
        let registers = state(vm, window);
        let shape = registers[ELEMENT].to_bits() as u32;
        let pos = registers[POSITION].to_bits();
        array_like_undef(&vm.heap, source, shape, pos, vm.intrinsics.object_proto)
    } else {
        source
            .as_object()
            .and_then(|id| super::dense_element(&vm.heap, id, index))
    }
}

pub(super) fn next_entry(
    vm: &mut Vm,
    window: usize,
    method: Method,
    source: Value,
) -> Option<(Value, Value)> {
    let payload = vm.heap.kind_payload_of(source.as_object()?).1;
    let mut cursor = state(vm, window)[POSITION].to_bits();
    let (key, value) = if method == Method::FOR_EACH_ENTRY {
        keyed::next_entry::<(Value, Value)>(vm, payload, &mut cursor)?
    } else {
        let member = keyed::next_entry::<Value>(vm, payload, &mut cursor)?;
        (member, member)
    };
    state(vm, window)[POSITION] = Value::from_bits(cursor);
    Some((value, key))
}

#[inline(always)]
pub(super) fn method_of_round(packed: u64) -> Method {
    let idx = ((packed >> super::METHOD_SHIFT) & 0xF) as u32;
    if idx == 10 {
        Method::ARRAY_FROM
    } else {
        Method(Method::FOR_EACH.0 + idx)
    }
}

#[inline(always)]
pub(in crate::vm::call) fn step_fast(
    vm: &mut Vm,
    reg_base: u32,
    ret_dst: u16,
    value: Value,
) -> bool {
    if ret_dst & 1 != 0 {
        return step_special(vm, reg_base, value);
    }
    if ret_dst & 2 != 0 {
        return super::step_action(vm, reg_base, value);
    }
    super::step_dense(vm, reg_base, value)
}

crate::vm::slot::slot_dispatch!(
    pub(super) fn step_special -> (step_special_slot, step_special_slow, step_special_body)(
        vm: &mut Vm,
        reg_base: u32,
        value: Value,
    ) -> bool
);

#[inline(always)]
fn step_special_body(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
    if vm.open_upvals_top > reg_base {
        return false;
    }
    let Some(window) = (reg_base as usize).checked_sub(STATE) else {
        return false;
    };
    let Some(rounds) = enter_fast_round(vm) else {
        return false;
    };
    let Some(tail) = vm.regs.get_mut(window..) else {
        return false;
    };
    let Some((st, args)) = tail.split_first_chunk_mut::<STATE>() else {
        return false;
    };
    let packed = st[METHOD].to_bits();
    if packed & super::FLAG_SLOW_ONLY != 0 {
        return false;
    }
    let write_argc = write_argc_of(packed);
    if args.len() <= write_argc {
        return false;
    }
    if packed & super::FLAG_ENTRIES != 0 {
        let next_fuel = if vm.fuel == u64::MAX {
            None
        } else if vm.fuel <= 1 {
            return false;
        } else {
            Some(vm.fuel - 1)
        };
        let payload = st[ELEMENT].to_bits() as u32;
        let cursor = st[POSITION].to_bits();
        let (val, key, next_cursor) = if packed & super::FLAG_MAP_ENTRY != 0 {
            let Some(table) = vm.heap.maps.get_raw(payload) else {
                return false;
            };
            let Some(((k, v), next_c)) = table.fast_live_at(cursor) else {
                return false;
            };
            (v, k, next_c)
        } else {
            let Some(table) = vm.heap.sets.get_raw(payload) else {
                return false;
            };
            let Some((m, next_c)) = table.fast_live_at(cursor) else {
                return false;
            };
            (m, m, next_c)
        };
        st[POSITION] = Value::from_bits(next_cursor);
        let source = if write_argc >= 3 {
            st[SOURCE]
        } else {
            Value::UNDEFINED
        };
        write_args(args, write_argc, val, key, source);
        super::commit_round(&mut vm.tier_up, &mut vm.fuel, rounds, next_fuel);
        finish_step_test(vm, window, write_argc);
        return true;
    }
    let next_pos = super::next_pos_of(packed);
    if next_pos >= super::end_of(packed) {
        return false;
    }
    let source = st[SOURCE];
    let Some(elem) = array_like_undef(
        &vm.heap,
        source,
        st[ELEMENT].to_bits() as u32,
        st[POSITION].to_bits(),
        vm.intrinsics.object_proto,
    ) else {
        return false;
    };
    if !charge_round(&mut vm.fuel, &mut vm.work_remainder, packed) {
        return false;
    }
    vm.tier_up.rounds = rounds;
    st[METHOD] = Value::from_bits(packed + 1);
    let result_elems = (st[END].to_bits() >> 16) as u32;
    write_indexed_args(st, args, write_argc, elem, next_pos);
    finish_step_test(vm, window, write_argc);
    let index = next_pos - 1;
    if vm.heap.elements.push_round_i32(result_elems, index, value) {
        return true;
    }
    finish_array_from_store(vm, reg_base, value)
}

#[inline(always)]
pub(super) fn array_like_undef(
    heap: &Heap,
    source: Value,
    saved_shape: u32,
    saved_pos: u64,
    object_proto: Option<ObjectId>,
) -> Option<Value> {
    let id = source.as_object()?;
    let header = heap.header(id);
    let expected_proto = if (saved_pos >> 47) != 0 {
        object_proto
    } else {
        None
    };
    (header.shape.0 == saved_shape
        && header.elements.is_none()
        && header.proto == expected_proto
        && (heap.shapes.global_proto_epoch() & ARRAY_FROM_EPOCH_MASK)
            == (saved_pos & ARRAY_FROM_EPOCH_MASK))
        .then_some(Value::UNDEFINED)
}

/// Handles unmapped `Array.from(items)` inside the shortcut without falling through
/// `call_native_slow` or running `collect_plain` twice on custom JS iterables.
#[inline(always)]
fn collect_array_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this_ctor: Value,
    items: Value,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    if crate::builtins::array::from::can_collect_plain(vm, items) {
        let base = vm.enter_roots();
        vm.root_temp(items);
        let collected = crate::vm::collect_plain_after_direct(vm, host, items);
        vm.exit_roots(base);
        match collected {
            Ok(Some(array)) => return array.to_bits(),
            Ok(None) => {}
            Err(error) => return Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
        }
    }
    match crate::builtins::array::from::from_plain_unmapped(vm, host, items, this_ctor) {
        Ok(array) => array.to_bits(),
        Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn start_array_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> u64 {
    if argc == 0 {
        return Value::EMPTY.to_bits();
    }
    let this_ctor = vm.regs[window + 1];
    if this_ctor.as_object() != vm.intrinsics.array_ctor {
        return Value::EMPTY.to_bits();
    }
    let items = vm.regs[window + 2];
    if argc == 1 || vm.regs[window + 3].is_undefined() {
        if items.is_nullish() {
            return Value::EMPTY.to_bits();
        }
        return collect_array_from(vm, host, this_ctor, items, instr_pc, resume_pc);
    }
    let Some(frame) = vm.frames.last() else {
        return Value::EMPTY.to_bits();
    };
    let depth = frame.call_depth(MAX_CALL_DEPTH);
    if vm.frames.len() >= depth || usize::from(a) + STATE > usize::from(WIDE_SLOT_BASE) {
        return Value::EMPTY.to_bits();
    }
    let callback = vm.regs[window + 3];
    let this_arg = if argc >= 3 {
        vm.regs[window + 4]
    } else {
        Value::UNDEFINED
    };
    let Some(callback_id) = callback.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let Some(entry) = find_plain(vm, callback_id).map(|target| target.entry) else {
        return Value::EMPTY.to_bits();
    };
    let Some(this) = constant_receiver(vm, entry, this_arg) else {
        return Value::EMPTY.to_bits();
    };
    let Some(items_id) = items.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let header = vm.heap.header(items_id);
    if header.kind == ObjectKind::Set && crate::vm::is_plain_set(vm, items_id) {
        if let Some(caller) = vm.frames.last_mut() {
            caller.set_pc(resume_pc);
        }
        return match crate::builtins::array::from::from_plain_set_mapped(
            vm, host, items, items_id, callback, this_arg,
        ) {
            Ok(array) => array.to_bits(),
            Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
        };
    }
    if header.kind == ObjectKind::Ordinary
        && Some(header.shape) == vm.intrinsics.collection_iterator_shape
        && header.proto == vm.intrinsics.set_iterator.proto
        && header.aux_u32 == crate::builtins::collections::weak::SET_VALUES
        && crate::vm::iter::builtin::set_iter_self_intact(vm)
    {
        if let Some(caller) = vm.frames.last_mut() {
            caller.set_pc(resume_pc);
        }
        return match crate::builtins::array::from::from_set_iterator_mapped(
            vm, host, items, items_id, callback, this_arg,
        ) {
            Ok(array) => array.to_bits(),
            Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
        };
    }
    if header.kind == ObjectKind::Proxy {
        if let Some(caller) = vm.frames.last_mut() {
            caller.set_pc(resume_pc);
        }
        return match crate::builtins::array::from::from_plain_mapped(
            vm, host, items, callback, this_arg, this_ctor,
        ) {
            Ok(array) => array.to_bits(),
            Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
        };
    }
    if header.kind != ObjectKind::Ordinary
        || !header.shape.is_dynamic()
        || header.elements.is_some()
        || (header.proto != vm.intrinsics.object_proto && header.proto.is_some())
    {
        return Value::EMPTY.to_bits();
    }
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    if let Some(proto) = header.proto
        && (plain_object::has_cached(vm, proto, iter_atom) != Some(false)
            || !crate::vm::inherits_no_index(vm, Some(proto)))
    {
        return Value::EMPTY.to_bits();
    }
    let Some(shape) = vm.heap.shapes.shape(header.shape) else {
        return Value::EMPTY.to_bits();
    };
    let len_val = if shape.prop_count() == 1 && shape.last_atom() == Atom::LENGTH {
        let slot = shape.last_slot();
        if slot.flags.is_accessor() {
            return Value::EMPTY.to_bits();
        }
        vm.heap.inline_value(items_id, slot.offset as u8)
    } else {
        if plain_object::has_cached(vm, items_id, iter_atom) != Some(false) {
            if let Some(caller) = vm.frames.last_mut() {
                caller.set_pc(resume_pc);
            }
            return match crate::builtins::array::from::from_plain_mapped(
                vm, host, items, callback, this_arg, this_ctor,
            ) {
                Ok(array) => array.to_bits(),
                Err(error) => Packed::from_call(fail_call(vm, instr_pc, error)).to_bits(),
            };
        }
        let Some(Some(value)) = plain_object::read(vm, items_id, Atom::LENGTH) else {
            return Value::EMPTY.to_bits();
        };
        value
    };
    let Some(len_i32) = len_val.as_i32() else {
        return Value::EMPTY.to_bits();
    };
    if len_i32 < 0 || (len_i32 as u32) > 1_000_000 {
        return Value::EMPTY.to_bits();
    }
    let length = len_i32 as u32;
    if length == 0 {
        return crate::vm::new_array(vm, ElementsKind::Empty).to_bits();
    }
    let saved_shape = header.shape.0;
    let has_proto = u64::from(header.proto.is_some());
    if length > 1024 && charge_dense_growth(vm, u64::from(length)).is_err() {
        return Value::EMPTY.to_bits();
    }
    let result = crate::vm::new_array(vm, ElementsKind::Empty);
    let saved_pos =
        (vm.heap.shapes.global_proto_epoch() & ARRAY_FROM_EPOCH_MASK) | (has_proto << 47);
    let params = entry.parameters();
    let write_argc = if entry.has(Entry::READS_EXTRA_ARGS) {
        2
    } else {
        params.min(2)
    };
    let packed = pack_state(Method::ARRAY_FROM, length, write_argc, params > 2);
    vm.claim_registers(window + STATE);
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    *state(vm, window) = [
        packed,
        items,
        callback,
        this,
        Value::from_bits(saved_pos),
        pack_params_epoch(params, 0),
        result,
        Value::from_bits(u64::from(saved_shape)),
    ];
    let outcome = match next(vm, host, window, &mut false) {
        Ok(None) => CallOutcome::Pushed,
        Ok(Some(value)) => {
            complete(vm, window, value);
            CallOutcome::Value(value)
        }
        Err(error) => fail_call(vm, instr_pc, error),
    };
    Packed::from_call(outcome).to_bits()
}
