// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B legacy `RegExp` statics and `RegExp.prototype.compile`.

use super::*;
use crate::builtins::meta;

const STATE_KEY: &str = "\0ks_regexp_legacy";
const SLOT_INPUT: usize = 0;
const CAPTURE_LIMIT: usize = 9;

fn dict_value(vm: &Vm, id: Oid, atom: Atom) -> Option<V> {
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
    if let Some(id) = vm.intrinsics.regexp_ctor {
        return Some(id);
    }
    let proto = vm.intrinsics.regexp_proto?;
    let ctor_atom = crate::atom::Atom::CONSTRUCTOR;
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

#[optimize(size)]
fn legacy_getter(vm: &mut Vm, _: H<'_>, this: V, _: &[V], magic: u16) -> R<V> {
    let span = match magic {
        0 => return get_slot(vm, this, SLOT_INPUT),
        1 => Span::Stored(SPAN_MATCH),
        2 => Span::Stored(SPAN_PAREN),
        3 => Span::Before,
        4 => Span::After,
        5..=13 => Span::Group(usize::from(magic - 5)),
        _ => unreachable!("invalid RegExp legacy getter magic"),
    };
    get_span(vm, this, &span)
}

#[optimize(size)]
fn legacy_set_input(vm: &mut Vm, host: H<'_>, this: V, args: &[V], _magic: u16) -> R<V> {
    let ctor = receiver_ctor(vm, this)?;
    let value = sv(to_str(vm, host, arg(args, 0))?);
    set_slot(vm, ctor, SLOT_INPUT, value);
    Ok(V::UNDEFINED)
}

const LEGACY_ACCESSORS: &[(&str, u16, bool)] = &[
    ("$1", 5, false),
    ("$2", 6, false),
    ("$3", 7, false),
    ("$4", 8, false),
    ("$5", 9, false),
    ("$6", 10, false),
    ("$7", 11, false),
    ("$8", 12, false),
    ("$9", 13, false),
    ("input", 0, true),
    ("$_", 0, true),
    ("lastMatch", 1, false),
    ("$&", 1, false),
    ("lastParen", 2, false),
    ("$+", 2, false),
    ("leftContext", 3, false),
    ("$`", 3, false),
    ("rightContext", 4, false),
    ("$'", 4, false),
];

#[inline(never)]
pub(super) fn install_legacy(vm: &mut Vm, ctor: Oid) -> R<()> {
    vm.root_temp(state);
    hidden_put(vm, ctor, STATE_KEY, state);
    for &(name, magic, setter) in LEGACY_ACCESSORS {
        let get = Some((legacy_getter as crate::vm::MagicNativeFnPtr, magic));
        let set = setter.then_some((legacy_set_input as crate::vm::MagicNativeFnPtr, 0));
        meta::install_magic_accessor(vm, ctor, name, get, set);
    }
    Ok(())
}

fn slice_span(vm: &mut Vm, input: Sid, start: u32, end: u32) -> Sid {
    let len = vm.heap.strings.len(input);
    let start = start.min(len);
    let end = end.min(len).max(start);
    vm.heap.strings.slice_view(input, start, end - start)
}

#[inline(always)]
pub(super) fn record_match_only(vm: &mut Vm, input: Sid, start: u32, end: u32) {
    let Some(elements) = state_elements(vm) else {
        return;
    };
    let pending = &mut vm.heap.regexp_lookups.legacy_pending;
    if let Some(prev) = pending.elements
        && prev != elements
    {
        vm.heap.flush_regexp_legacy();
    }
    let pending = &mut vm.heap.regexp_lookups.legacy_pending;
    pending.elements = Some(elements);
    pending.input = input;
    pending.start = start;
    pending.end = end;
}

        return;
    };
        return;
    };
        return;
    };
    slots[SPAN_MATCH] = V::from_i32(whole.0 as i32);
    slots[SPAN_MATCH + 1] = V::from_i32(whole.1 as i32);
    }
}

pub(super) fn regexp_compile(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    with_roots(vm, |vm| {
        let id = this.as_object().ok_or_else(|| type_err(BAD))?;
        let Some(proto) = vm.intrinsics.regexp_proto else {
            return Err(type_err(BAD));
        };
        if vm.heap.kind_of(id) != ObjectKind::RegExp || vm.heap.proto_of(id) != Some(proto) {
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
                vm.root_temp(sv(data.source));
                (data.source, flags)
            }
            None => {
                let source = if pattern.is_undefined() {
                    Sid::EMPTY
                } else {
                    to_str(vm, host, pattern)?
                };
                vm.root_temp(sv(source));
                let bits = if flags_arg.is_undefined() {
                    Flags(0)
                } else {
                    parse_flags(vm, host, flags_arg)?
                };
                (source, bits)
            }
        };
        let compiled = compiled_for(vm, source, bits)?;
        let mut header = vm.heap.header(id);
        header.set_regexp(source, bits.0, compiled);
        vm.heap.set_header(id, &header);
        set_last_index(vm, host, this, V0)?;
        Ok(this)
    })
}
