// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B legacy `RegExp` statics and `RegExp.prototype.compile`.

use super::*;
use crate::heap::ElementsKind;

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

fn get_span(vm: &mut Vm, this: V, span: &Span) -> R<V> {
    receiver_ctor(vm, this)?;
    search_last(vm, this)?;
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

fn state_of_realm(vm: &mut Vm) -> Option<Oid> {
    let proto = vm.intrinsics.regexp_proto?;
    if let Some((owner, state)) = vm.heap.regexp_lookups.legacy
        && owner == proto
    {
        return Some(state);
    }
    let state = hidden_get(vm, proto, STATE_KEY)?.as_object()?;
    vm.heap.regexp_lookups.legacy = Some((proto, state));
    Some(state)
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
    write_match(vm, input, matched);
}

thread_local! {
    /// The pattern of the last match, if nobody has asked yet where that match is.
    static UNSEARCHED: std::cell::RefCell<Option<Rc<CompiledPattern>>> = const { std::cell::RefCell::new(None) };
}

/// Records that `compiled` matches `input` without knowing where.
pub(super) fn record_later(vm: &mut Vm, input: Sid, compiled: Rc<CompiledPattern>) {
    let Some(elements) = state_of_realm(vm).and_then(|state| vm.heap.elements_of(state)) else {
        return;
    };
    let Some(mut kind) = vm.heap.elements.get_mut_same_bytes(elements) else {
        return;
    };
    if let ElementsKind::PackedValues(slots) = &mut *kind
        && let Some(slots) = slots.get_mut(..SLOT_COUNT)
    {
        slots[SLOT_INPUT] = sv(input);
        slots[SLOT_SUBJECT] = sv(input);
        UNSEARCHED.with(|cell| *cell.borrow_mut() = Some(compiled));
    }
}

/// Searches again for the last match, now that a script asks about it.
fn search_last(vm: &mut Vm, this: V) -> R<()> {
    let Some(compiled) = UNSEARCHED.with(|cell| cell.borrow_mut().take()) else {
        return Ok(());
    };
    let subject = get_slot(vm, this, SLOT_SUBJECT)?;
    let subject = subject.as_string().unwrap_or(Sid::EMPTY);
    if let Some(matched) = compiled.exec_heap_fuel(vm, subject, 0)? {
        write_match(vm, subject, &matched);
    }
    Ok(())
}

/// The same for a RegExp that is known to be one of this realm.
pub(super) fn write_match(vm: &mut Vm, input: Sid, matched: &RegExpMatch) {
    UNSEARCHED.with(|cell| cell.borrow_mut().take());
    let Some(elements) = state_of_realm(vm).and_then(|state| vm.heap.elements_of(state)) else {
        return;
    };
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
    let groups = matched.captures.iter().take(CAPTURE_LIMIT);
    slots[SLOT_GROUPS] = num(groups.len() as u32);
    let mut put = |slot: usize, range: Option<&Range<u32>>| {
        let (start, end) = range.map_or((0, 0), |range| (range.start, range.end));
        slots[slot] = num(start);
        slots[slot + 1] = num(end);
    };
    put(SPAN_MATCH, Some(&matched.range));
    put(SPAN_PAREN, matched.captures.last().and_then(Option::as_ref));
    for (index, capture) in groups.enumerate() {
        put(SPAN_CAPTURES + 2 * index, capture.as_ref());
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
        *data = RegExpData::new(source, canonical_id, bits.0);
    }
    set_last_index(vm, host, this, V0)?;
    Ok(this)
}
