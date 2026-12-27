// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B legacy `RegExp` statics and `RegExp.prototype.compile`.

use super::*;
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

#[optimize(size)]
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

#[optimize(size)]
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

#[optimize(size)]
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

fn get_input(vm: &mut Vm, _: H<'_>, this: V, _: &[V]) -> R<V> {
    get_slot(vm, this, SLOT_INPUT)
}

macro_rules! span_getter {
    ($name:ident, $span:expr) => {
        fn $name(vm: &mut Vm, _: H<'_>, this: V, _: &[V]) -> R<V> {
            get_span(vm, this, &$span)
        }
    };
}

span_getter!(get_last_match, Span::Stored(SPAN_MATCH));
span_getter!(get_last_paren, Span::Stored(SPAN_PAREN));
span_getter!(get_left, Span::Before);
span_getter!(get_right, Span::After);
span_getter!(get_cap1, Span::Group(0));
span_getter!(get_cap2, Span::Group(1));
span_getter!(get_cap3, Span::Group(2));
span_getter!(get_cap4, Span::Group(3));
span_getter!(get_cap5, Span::Group(4));
span_getter!(get_cap6, Span::Group(5));
span_getter!(get_cap7, Span::Group(6));
span_getter!(get_cap8, Span::Group(7));
span_getter!(get_cap9, Span::Group(8));

fn set_input(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    vm.heap.flush_regexp_legacy();
    let ctor = receiver_ctor(vm, this)?;
    let value = sv(to_str(vm, host, arg(args, 0))?);
    set_slot(vm, ctor, SLOT_INPUT, value);
    Ok(V::UNDEFINED)
}

#[optimize(size)]
fn add_accessor(vm: &mut Vm, ctor: Oid, name: &str, getter: NFn, setter: Option<NFn>) {
    let atom = vm.atoms.intern(name);
    let display = format!("get {name}");
    let get_name = vm.atoms.intern(&display);
    let get_fn = native_function(vm, get_name, &display, getter, 0);
    let set_fn = match setter {
        Some(func) => {
            let display = format!("set {name}");
            let set_name = vm.atoms.intern(&display);
            native_function(vm, set_name, &display, func, 1)
        }
        None => V::UNDEFINED,
    };
    let raw = vm.heap.header(ctor).aux;
    if let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) {
        dict.insert(atom, ACCESSOR, get_fn, set_fn);
    }
}

#[inline(never)]
#[optimize(size)]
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

#[optimize(size)]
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
    let (start, end) = whole;
    slots[SPAN_MATCH] = V::from_i32(start as i32);
    slots[SPAN_MATCH + 1] = V::from_i32(end as i32);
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

#[optimize(size)]
pub(super) fn record_plain(
    vm: &mut Vm,
    input: Sid,
    range: Range<u32>,
    captures: &[Option<Range<u32>>],
) {
    let pair = |r: &Range<u32>| (r.start, r.end);
    let last = captures.last().and_then(|c| c.as_ref().map(pair));
    write_slots(vm, input, pair(&range), last, captures.len(), |i| {
        captures[i].as_ref().map(pair)
    });
}

#[optimize(size)]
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
    let pair = |r: &Range<usize>| (r.start as u32, r.end as u32);
    let last = captures.last().and_then(|c| c.as_ref().map(pair));
    write_slots(vm, input, pair(range), last, captures.len(), |i| {
        captures[i].as_ref().map(pair)
    });
}

/// Records legacy statics from pre-copied stack spans after a direct replace loop.
/// Falls through to `record_match_only` when the pattern has no capture groups.
#[optimize(size)]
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
    write_slots(vm, input, whole, last_paren, count, |i| {
        caps.get(i).copied().flatten()
    });
}

#[optimize(size)]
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

#[optimize(size)]
pub(super) fn regexp_compile(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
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
    let compiled = compiled_for(vm, source, bits)?;
    let mut header = vm.heap.header(id);
    header.set_regexp(source, bits.0, compiled);
    vm.heap.set_header(id, &header);
    set_last_index(vm, host, this, V0)?;
    Ok(this)
}
