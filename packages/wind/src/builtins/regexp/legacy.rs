// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B legacy `RegExp` statics and `RegExp.prototype.compile`.

use super::*;
use alloc::vec;

use crate::builtins::meta;
use crate::heap::ElementsKind;
use crate::value::ElementsId;

const STATE_KEY: &str = "\0ks_regexp_legacy";
const SLOT_INPUT: usize = 0;
const SLOT_SUBJECT: usize = 1;
const SLOT_GROUPS: usize = 2;
const SPAN_MATCH: usize = 3;
const SPAN_PAREN: usize = 5;
const SPAN_CAPTURES: usize = 7;
const CAPTURE_LIMIT: usize = 9;
const SLOT_COUNT: usize = SPAN_CAPTURES + 2 * CAPTURE_LIMIT;

/// Which part of the last subject a static stands for. The strings are cut when a script reads
/// them, because nearly every match is recorded and nearly none is asked about.
enum Span {
    Stored(usize),
    Group(usize),
    Before,
    After,
}

fn dict_value(vm: &Vm, id: Oid, atom: Atom) -> Option<V> {
    crate::builtins::object::own_entry(vm, id, atom).map(|entry| entry.value)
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
    vm.heap.flush_regexp_legacy();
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

fn get_span(vm: &mut Vm, this: V, span: &Span) -> R<V> {
    let subject = get_slot(vm, this, SLOT_SUBJECT)?;
    let subject = subject.as_string().unwrap_or(Sid::EMPTY);
    let mut edge = |slot| -> R<u32> {
        let value = get_slot(vm, this, slot)?;
        Ok(value.as_f64().unwrap_or(0.0) as u32)
    };
    let (start, end) = match *span {
        Span::Stored(slot) => (edge(slot)?, edge(slot + 1)?),
        // The slots of the other groups still hold an older match. Clearing all nine would be
        // work for every match, and most patterns have no groups.
        Span::Group(index) if index as u32 >= edge(SLOT_GROUPS)? => (0, 0),
        Span::Group(index) => {
            let slot = SPAN_CAPTURES + 2 * index;
            (edge(slot)?, edge(slot + 1)?)
        }
        Span::Before => (0, edge(SPAN_MATCH)?),
        Span::After => (edge(SPAN_MATCH + 1)?, u32::MAX),
    };
    Ok(sv(slice_span(vm, subject, start, end)))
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
    vm.heap.flush_regexp_legacy();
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
    vm.heap.flush_regexp_legacy();
    let mut slots = vec![V0; SLOT_COUNT];
    slots[SLOT_INPUT] = sv(Sid::EMPTY);
    slots[SLOT_SUBJECT] = sv(Sid::EMPTY);
    let state = make_array_owned(vm, slots)?;
    vm.root_temp(state);
    hidden_put(vm, ctor, STATE_KEY, state);
    // The prototype is a root of its realm, so a cached state stays alive even after a script
    // drops the constructor.
    if let Some(proto) = vm.intrinsics.regexp_proto {
        hidden_put(vm, proto, STATE_KEY, state);
    }
    vm.heap.regexp_lookups.legacy = None;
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
fn state_elements(vm: &mut Vm) -> Option<ElementsId> {
    let proto = vm.intrinsics.regexp_proto?;
    if let Some((owner, elements)) = vm.heap.regexp_lookups.legacy
        && owner == proto
    {
        return Some(elements);
    }
    state_elements_slow(vm, proto)
}

#[cold]
#[inline(never)]
fn state_elements_slow(vm: &mut Vm, proto: Oid) -> Option<ElementsId> {
    let state = hidden_get(vm, proto, STATE_KEY)?.as_object()?;
    let elements = vm.heap.elements_of(state)?;
    vm.heap.regexp_lookups.legacy = Some((proto, elements));
    Some(elements)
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
    pending.groups = 0;
}

fn write_slots(
    vm: &mut Vm,
    input: Sid,
    whole: (u32, u32),
    last_paren: Option<(u32, u32)>,
    count: usize,
    mut capture: impl FnMut(usize) -> Option<(u32, u32)>,
) {
    let Some(elements) = state_elements(vm) else {
        return;
    };
    let pending = &mut vm.heap.regexp_lookups.legacy_pending;
    if pending.elements == Some(elements) {
        pending.elements = None;
    } else if pending.elements.is_some() {
        vm.heap.flush_regexp_legacy();
    }
    let Some(mut kind) = vm.heap.elements.get_mut_same_bytes(elements) else {
        return;
    };
    let ElementsKind::PackedValues(slots) = &mut *kind else {
        return;
    };
    let Some(slots) = slots.get_mut(..SLOT_COUNT) else {
        return;
    };
    slots[SLOT_INPUT] = sv(input);
    slots[SLOT_SUBJECT] = sv(input);
    let groups = count.min(CAPTURE_LIMIT);
    slots[SLOT_GROUPS] = V::from_i32(groups as i32);
    slots[SPAN_MATCH] = V::from_i32(whole.0 as i32);
    slots[SPAN_MATCH + 1] = V::from_i32(whole.1 as i32);
    let (start, end) = last_paren.unwrap_or((0, 0));
    slots[SPAN_PAREN] = V::from_i32(start as i32);
    slots[SPAN_PAREN + 1] = V::from_i32(end as i32);
    for index in 0..groups {
        let (start, end) = capture(index).unwrap_or((0, 0));
        let slot = SPAN_CAPTURES + 2 * index;
        slots[slot] = V::from_i32(start as i32);
        slots[slot + 1] = V::from_i32(end as i32);
    }
}

pub(super) fn record_plain(
    vm: &mut Vm,
    input: Sid,
    range: Range<u32>,
    captures: &[Option<Range<u32>>],
) {
    if captures.is_empty() {
        record_match_only(vm, input, range.start, range.end);
        return;
    }
    let pair = |r: &Range<u32>| (r.start, r.end);
    let last = captures.last().and_then(|c| c.as_ref().map(pair));
    write_slots(vm, input, pair(&range), last, captures.len(), |i| {
        captures[i].as_ref().map(pair)
    });
}

pub(super) fn record_scratch(
    vm: &mut Vm,
    input: Sid,
    range: &Range<usize>,
    captures: &[Option<Range<usize>>],
) {
    if captures.is_empty() {
        record_match_only(vm, input, range.start as u32, range.end as u32);
        return;
    }
    let Some(elements) = state_elements(vm) else {
        return;
    };
    if let Some(prev) = vm.heap.regexp_lookups.legacy_pending.elements
        && prev != elements
    {
        vm.heap.flush_regexp_legacy();
    }
    let pair = |r: &Range<usize>| (r.start as u32, r.end as u32);
    let groups = captures.len().min(CAPTURE_LIMIT);
    let pending = &mut vm.heap.regexp_lookups.legacy_pending;
    pending.elements = Some(elements);
    pending.input = input;
    pending.start = range.start as u32;
    pending.end = range.end as u32;
    pending.groups = groups as u8;
    pending.last_paren = captures
        .last()
        .and_then(|c| c.as_ref().map(pair))
        .unwrap_or((0, 0));
    for (slot, cap) in pending.caps[..groups].iter_mut().zip(captures) {
        *slot = cap.as_ref().map(pair).unwrap_or((0, 0));
    }
}

/// Records legacy statics from pre-copied stack spans after a direct replace loop.
/// Kept single-caller so it inlines into `replace_cached` without enum dispatch.
pub(super) fn record_direct_captures(
    vm: &mut Vm,
    input: Sid,
    whole: (u32, u32),
    last_paren: Option<(u32, u32)>,
    count: usize,
    caps: &[Option<(u32, u32)>],
) {
    if count == 0 {
        record_match_only(vm, input, whole.0, whole.1);
        return;
    }
    let Some(elements) = state_elements(vm) else {
        return;
    };
    if let Some(prev) = vm.heap.regexp_lookups.legacy_pending.elements
        && prev != elements
    {
        vm.heap.flush_regexp_legacy();
    }
    let groups = count.min(CAPTURE_LIMIT);
    let pending = &mut vm.heap.regexp_lookups.legacy_pending;
    pending.elements = Some(elements);
    pending.input = input;
    pending.start = whole.0;
    pending.end = whole.1;
    pending.groups = groups as u8;
    pending.last_paren = last_paren.unwrap_or((0, 0));
    for (index, slot) in pending.caps[..groups].iter_mut().enumerate() {
        *slot = caps.get(index).copied().flatten().unwrap_or((0, 0));
    }
}

pub(super) fn record_scratch_id(
    vm: &mut Vm,
    rx_id: Oid,
    input: Sid,
    range: &Range<usize>,
    captures: &[Option<Range<usize>>],
) {
    if vm.heap.proto_of(rx_id) == vm.intrinsics.regexp_proto {
        record_scratch(vm, input, range, captures);
    }
}

pub(super) fn record_match_id(vm: &mut Vm, rx_id: Oid, input: Sid, matched: &RegExpMatch) {
    if vm.heap.proto_of(rx_id) == vm.intrinsics.regexp_proto {
        record_plain(vm, input, matched.range.clone(), &matched.captures);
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
