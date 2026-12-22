// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B legacy `RegExp` statics and `RegExp.prototype.compile`.

use super::*;

const STATE_KEY: &str = "\0ks_regexp_legacy";
const SLOT_INPUT: usize = 0;
const SLOT_LAST_MATCH: usize = 1;
const SLOT_LAST_PAREN: usize = 2;
const SLOT_LEFT: usize = 3;
const SLOT_RIGHT: usize = 4;
const SLOT_CAPTURES: usize = 5;
const SLOT_COUNT: usize = 14;
const CAPTURE_LIMIT: usize = 9;

fn dict_value(vm: &Vm, id: Oid, atom: Atom) -> Option<V> {
    let header = vm.heap.header(id);
    if header.shape != ShapeId::DICT {
        return None;
    }
    vm.heap
        .dicts
        .get_raw(header.aux)?
        .get(atom)
        .map(|entry| entry.value)
}

pub(super) fn hidden_get(vm: &mut Vm, id: Oid, key: &str) -> Option<V> {
    let atom = crate::builtins::generator::slots::hidden_slot_atom(vm, key);
    dict_value(vm, id, atom)
}

pub(super) fn hidden_put(vm: &mut Vm, id: Oid, key: &str, value: V) {
    let atom = crate::builtins::generator::slots::hidden_slot_atom(vm, key);
    dict_put_atom(vm, id, atom, PFlags::NONE, value);
}

pub(super) fn intrinsic_ctor(vm: &mut Vm) -> Option<Oid> {
    let global_atom = vm.atoms.intern("RegExp");
    if let Some(binding) = vm.global_binding(global_atom)
        && let Some(id) = binding.value.as_object()
        && vm.heap.kind_of(id) == ObjectKind::NativeFn
        && hidden_get(vm, id, STATE_KEY).is_some()
    {
        return Some(id);
    }
    let proto = vm.intrinsics.regexp_proto?;
    let ctor_atom = vm.atoms.intern("constructor");
    let id = dict_value(vm, proto, ctor_atom)?.as_object()?;
    (vm.heap.kind_of(id) == ObjectKind::NativeFn).then_some(id)
}

fn receiver_ctor(vm: &mut Vm, this: V) -> R<Oid> {
    let this_id = this
        .as_object()
        .ok_or_else(|| type_err("RegExp legacy accessor called on non-RegExp"))?;
    let ctor = intrinsic_ctor(vm)
        .ok_or_else(|| type_err("RegExp legacy accessor called on non-RegExp"))?;
    if this_id != ctor {
        return Err(type_err("RegExp legacy accessor called on non-RegExp"));
    }
    Ok(ctor)
}

fn state_object(vm: &mut Vm, ctor: Oid) -> R<Oid> {
    hidden_get(vm, ctor, STATE_KEY)
        .and_then(V::as_object)
        .ok_or_else(|| type_err("missing RegExp legacy state"))
}

fn get_slot(vm: &mut Vm, this: V, slot: usize) -> R<V> {
    let ctor = receiver_ctor(vm, this)?;
    let state = state_object(vm, ctor)?;
    let elements = vm
        .heap
        .header(state)
        .elements
        .ok_or_else(|| type_err("missing RegExp legacy state"))?;
    Ok(vm
        .heap
        .elements
        .get_elem(elements, slot as u32)
        .unwrap_or(V::UNDEFINED))
}

fn set_slot(vm: &mut Vm, ctor: Oid, slot: usize, value: V) {
    let Some(state) = hidden_get(vm, ctor, STATE_KEY).and_then(V::as_object) else {
        return;
    };
    let Some(elements) = vm.heap.header(state).elements else {
        return;
    };
    vm.heap.elements.set_elem(elements, slot as u32, value);
}

macro_rules! slot_getter {
    ($name:ident, $slot:expr) => {
        fn $name(vm: &mut Vm, _: H<'_>, this: V, _: &[V]) -> R<V> {
            get_slot(vm, this, $slot)
        }
    };
}

slot_getter!(get_input, SLOT_INPUT);
slot_getter!(get_last_match, SLOT_LAST_MATCH);
slot_getter!(get_last_paren, SLOT_LAST_PAREN);
slot_getter!(get_left, SLOT_LEFT);
slot_getter!(get_right, SLOT_RIGHT);
slot_getter!(get_cap1, SLOT_CAPTURES);
slot_getter!(get_cap2, SLOT_CAPTURES + 1);
slot_getter!(get_cap3, SLOT_CAPTURES + 2);
slot_getter!(get_cap4, SLOT_CAPTURES + 3);
slot_getter!(get_cap5, SLOT_CAPTURES + 4);
slot_getter!(get_cap6, SLOT_CAPTURES + 5);
slot_getter!(get_cap7, SLOT_CAPTURES + 6);
slot_getter!(get_cap8, SLOT_CAPTURES + 7);
slot_getter!(get_cap9, SLOT_CAPTURES + 8);

fn set_input(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    let ctor = receiver_ctor(vm, this)?;
    let value = sv(to_str(vm, host, arg(args, 0))?);
    set_slot(vm, ctor, SLOT_INPUT, value);
    Ok(V::UNDEFINED)
}

fn add_accessor(vm: &mut Vm, ctor: Oid, name: &str, getter: NFn, setter: Option<NFn>) {
    let atom = vm.atoms.intern(name);
    let get_name = vm.atoms.intern(&format!("get {name}"));
    let get_fn = vm.register_native(get_name, getter);
    set_function_meta(vm, get_fn, &format!("get {name}"), 0);
    clear_ctor(vm, get_fn);
    let set_fn = if let Some(func) = setter {
        let set_name = vm.atoms.intern(&format!("set {name}"));
        let native = vm.register_native(set_name, func);
        set_function_meta(vm, native, &format!("set {name}"), 1);
        clear_ctor(vm, native);
        native
    } else {
        V::UNDEFINED
    };
    let raw = vm.heap.header(ctor).aux;
    if let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) {
        dict.insert(atom, ACCESSOR, get_fn, set_fn);
    }
}

pub(super) fn install_legacy(vm: &mut Vm, ctor: Oid) -> R<()> {
    let empty = sval(vm, "");
    let state = make_array(vm, &[empty; SLOT_COUNT])?;
    vm.root_temp(state);
    hidden_put(vm, ctor, STATE_KEY, state);
    add_accessor(vm, ctor, "$1", get_cap1, None);
    add_accessor(vm, ctor, "$2", get_cap2, None);
    add_accessor(vm, ctor, "$3", get_cap3, None);
    add_accessor(vm, ctor, "$4", get_cap4, None);
    add_accessor(vm, ctor, "$5", get_cap5, None);
    add_accessor(vm, ctor, "$6", get_cap6, None);
    add_accessor(vm, ctor, "$7", get_cap7, None);
    add_accessor(vm, ctor, "$8", get_cap8, None);
    add_accessor(vm, ctor, "$9", get_cap9, None);
    add_accessor(vm, ctor, "input", get_input, Some(set_input));
    add_accessor(vm, ctor, "$_", get_input, Some(set_input));
    add_accessor(vm, ctor, "lastMatch", get_last_match, None);
    add_accessor(vm, ctor, "$&", get_last_match, None);
    add_accessor(vm, ctor, "lastParen", get_last_paren, None);
    add_accessor(vm, ctor, "$+", get_last_paren, None);
    add_accessor(vm, ctor, "leftContext", get_left, None);
    add_accessor(vm, ctor, "$`", get_left, None);
    add_accessor(vm, ctor, "rightContext", get_right, None);
    add_accessor(vm, ctor, "$'", get_right, None);
    Ok(())
}

fn slice_span(vm: &mut Vm, input: Sid, start: u32, end: u32) -> Sid {
    let len = vm.heap.strings.len(input);
    let start = start.min(len);
    let end = end.min(len).max(start);
    vm.heap.strings.slice_view(input, start, end - start)
}

pub(super) fn record_match(vm: &mut Vm, rx: V, input: Sid, matched: &RegExpMatch) {
    let Some(rx_id) = rx.as_object() else {
        return;
    };
    if vm.heap.kind_of(rx_id) != ObjectKind::RegExp {
        return;
    }
    if vm.heap.proto_of(rx_id) != vm.intrinsics.regexp_proto {
        return;
    }
    let Some(ctor) = intrinsic_ctor(vm) else {
        return;
    };
    let Some(state) = hidden_get(vm, ctor, STATE_KEY).and_then(V::as_object) else {
        return;
    };
    let Some(elements) = vm.heap.header(state).elements else {
        return;
    };
    let input_units = vm.heap.strings.len(input);
    let mut ids = [Sid::EMPTY; SLOT_COUNT];
    ids[SLOT_INPUT] = input;
    ids[SLOT_LAST_MATCH] = slice_span(vm, input, matched.range.start, matched.range.end);
    let last_paren = matched.captures.iter().rev().flatten().next().cloned();
    ids[SLOT_LAST_PAREN] = last_paren.as_ref().map_or(Sid::EMPTY, |range| {
        slice_span(vm, input, range.start, range.end)
    });
    ids[SLOT_LEFT] = slice_span(vm, input, 0, matched.range.start);
    ids[SLOT_RIGHT] = slice_span(vm, input, matched.range.end, input_units);
    for index in 0..CAPTURE_LIMIT {
        ids[SLOT_CAPTURES + index] = matched
            .captures
            .get(index)
            .and_then(Option::as_ref)
            .map_or(Sid::EMPTY, |range| {
                slice_span(vm, input, range.start, range.end)
            });
    }
    let values: Vec<V> = ids.iter().map(|&id| sv(id)).collect();
    for &value in &values {
        vm.root_temp(value);
    }
    let mut written = false;
    if let Some(mut kind) = vm.heap.elements.get_mut_same_bytes(elements)
        && let crate::heap::ElementsKind::PackedValues(slots) = &mut *kind
        && slots.len() >= values.len()
    {
        for (index, &value) in values.iter().enumerate() {
            slots[index] = value;
        }
        written = true;
    }
    if !written {
        for (index, &value) in values.iter().enumerate() {
            vm.heap.elements.set_elem(elements, index as u32, value);
        }
    }
}

pub(super) fn regexp_compile(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    let id = this.as_object().ok_or_else(|| type_err(BAD))?;
    if vm.heap.kind_of(id) != ObjectKind::RegExp {
        return Err(type_err(BAD));
    }
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return Err(type_err(BAD));
    };
    if vm.heap.proto_of(id) != Some(proto) {
        return Err(type_err(BAD));
    }
    let pattern = arg(args, 0);
    let flags_arg = arg(args, 1);
    let (source, bits) = match regexp_id(vm, pattern) {
        Some(pattern_id) => {
            if !flags_arg.is_undefined() {
                return Err(type_err("RegExp.prototype.compile flags must be undefined"));
            }
            let (_, data, flags) = regexp_data(vm, V::from_object(pattern_id))?;
            (data.source, flags)
        }
        None => {
            let source = if pattern.is_undefined() {
                Sid::EMPTY
            } else {
                to_str(vm, host, pattern)?
            };
            let bits = if flags_arg.is_undefined() {
                Flags(0)
            } else {
                parse_flags(vm, host, flags_arg)?
            };
            (source, bits)
        }
    };
    compiled_for(vm, source, bits)?;
    let canonical = regexp_flags_to_string(bits);
    let canonical_id = vm.heap.strings.intern_latin1(canonical.as_bytes());
    let raw = vm.heap.header(id).payload as u32;
    if let Some(mut data) = vm.heap.regexps.get_raw_mut(raw) {
        data.source = source;
        data.flags = canonical_id;
        data.flags_bits = u32::from(bits.0);
    }
    set_last_index(vm, host, this, V0)?;
    Ok(this)
}
