// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use super::engine::Matches;
use super::*;
use crate::builtins::regexp_cache::regexp_shape;
pub(super) use crate::builtins::regexp_cache::last_index_atom;
use crate::builtins::regexp_cache::ScratchGuard;
use crate::error::JsError;
use crate::heap::{FLAG_IS_PROTO, RegExpProtocol};
use crate::string::{MAX_STRING_UNITS, Text, TextBuilder};
use crate::vm::property::{read_own_slot, write_own_slot};
use crate::vm::with_callback;

/// The `$` reference marker in a replacement template.
const DOLLAR: u16 = b'$' as u16;

pub(super) fn match_shape(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.heap.regexp_lookups.match_shape {
        return shape;
    }
    let mut shape = ShapeId::DENSE_ARRAY;
    for name in ["index", "input", "groups"] {
        let atom = vm.atoms.intern(name);
        shape = vm.heap.shapes.transition(shape, atom, PFlags::DEFAULT);
    }
    vm.heap.regexp_lookups.match_shape = Some(shape);
    shape
}

pub(super) fn dict_of(vm: &Vm, id: Oid) -> Option<&DictObject> {
    let header = vm.heap.header(id);
    let raw = (header.shape == ShapeId::DICT).then_some(header.aux)?;
    vm.heap.dicts.get_raw(raw)
}

pub(super) fn is_native(vm: &Vm, value: V, func: NFn) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    header.kind == ObjectKind::NativeFn
        && vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| std::ptr::fn_addr_eq(native.func, func))
}

/// Every write to a prototype moves the epoch that inline caches depend on, so the ten lookups
/// run again only after a write to this one or to the few others that share its epoch.
pub(super) fn protocol(vm: &mut Vm) -> RegExpProtocol {
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return RegExpProtocol::default();
    };
    let epoch = vm.heap.shapes.proto_epoch_for(proto);
    if let Some((seen, owner, verdict)) = vm.heap.regexp_lookups.protocol
        && seen == epoch
        && owner == proto
    {
        return verdict;
    }
    // The lookups behind `exec`, `flags` and the flag getters that scripts can replace or
    // observe. While all of them are built in, skipping them changes nothing a script can see.
    let exec = [
        ("exec", regexp_exec as NFn),
        ("flags", regexp_flags_get as NFn),
    ]
    .into_iter()
    .chain(FLAG_GETTERS.iter().copied())
    .all(|(name, func)| {
        let atom = vm.atoms.intern(name);
        let entry = dict_of(vm, proto).and_then(|dict| dict.get(atom));
        entry.is_some_and(|entry| is_native(vm, entry.value, func))
    });
    let has_symbol = |proto: Oid, symbol: SymbolId, func: NFn| {
        let atom = Atom::from_symbol(symbol);
        dict_of(vm, proto)
            .and_then(|dict| dict.get(atom))
            .is_some_and(|entry| !entry.flags.is_accessor() && is_native(vm, entry.value, func))
    };
    let mut bits = 0u8;
    if exec {
        bits |= RegExpProtocol::EXEC;
    }
    let match_sym = has_symbol(proto, SYMBOL_MATCH, regexp_match);
    if match_sym {
        bits |= RegExpProtocol::MATCH;
    }
    if match_sym && has_symbol(proto, SYMBOL_REPLACE, regexp_replace) {
        bits |= RegExpProtocol::REPLACE;
    }
    if has_symbol(proto, SYMBOL_SEARCH, regexp_search) {
        bits |= RegExpProtocol::SEARCH;
    }
    if has_symbol(proto, SYMBOL_SPLIT, regexp_split) {
        bits |= RegExpProtocol::SPLIT;
    }
    let verdict = RegExpProtocol::from_bits(bits);
    vm.heap.regexp_lookups.protocol = Some((epoch, proto, verdict));
    verdict
}

/// Where `lastIndex` is, if it takes no script to read or write it. A RegExp that serves as a
/// prototype is left out, because writes to those have to reach the inline caches.
#[derive(Clone, Copy)]
enum LastIndex {
    Inline0,
    Slot(u16),
    Entry,
}

#[derive(Clone, Copy)]
pub(super) struct PlainRx {
    pub(super) id: Oid,
    pub(super) data: RegExpData,
    pub(super) flags: Flags,
    tracked: bool,
    place: LastIndex,
    last_index_raw: V,
    last_index: f64,
    pub(super) protocol: RegExpProtocol,
}

fn last_index(vm: &mut Vm, id: Oid) -> Option<(LastIndex, V, f64)> {
    let header = vm.heap.header(id);
    if header.flags & FLAG_IS_PROTO != 0 {
        return None;
    }
    let (place, flags, value) = if header.shape == regexp_shape(vm) && header.inline_cap > 0 {
        (
            LastIndex::Inline0,
            PFlags::WRITABLE,
            vm.heap.inline_value(id, 0),
        )
    } else if header.shape == ShapeId::DICT {
        let atom = last_index_atom(vm);
        let entry = dict_of(vm, id)?.iter().next()?;
        let known = (entry.atom == atom).then_some(LastIndex::Entry)?;
        (known, entry.flags, entry.value)
    } else {
        let atom = last_index_atom(vm);
        let slot = vm.heap.shapes.lookup(header.shape, atom)?;
        let value = read_own_slot(vm, id, header, slot.offset);
        (LastIndex::Slot(slot.offset), slot.flags, value)
    };
    let usable = flags.is_writable() && !flags.is_accessor();
    let number = value.as_f64().filter(|_| usable)?;
    Some((place, value, number))
}

fn store_last_index_direct(
    vm: &mut Vm,
    id: Oid,
    place: LastIndex,
    current: V,
    index: u32,
) -> R<()> {
    let next = num(index);
    if current.0 == next.0 {
        return Ok(());
    }
    match place {
        LastIndex::Inline0 => {
            vm.heap.set_inline_primitive(id, 0, next);
            Ok(())
        }
        LastIndex::Slot(offset) => write_own_slot(vm, id, offset, next),
        LastIndex::Entry => {
            let raw = vm.heap.header(id).aux;
            if let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(raw)
                && let Some(entry) = dict.iter_mut().next()
            {
                entry.value = next;
            }
            Ok(())
        }
    }
}

pub(super) fn plain_rx(vm: &mut Vm, rx: V) -> Option<PlainRx> {
    let id = rx.as_object()?;
    let header = vm.heap.header(id);
    let proto = vm.intrinsics.regexp_proto?;
    if header.kind != ObjectKind::RegExp
        || header.proto != Some(proto)
        || header.flags & FLAG_IS_PROTO != 0
    {
        return None;
    }
    let (place, raw_li) = if header.shape == regexp_shape(vm) && header.inline_cap > 0 {
        (LastIndex::Inline0, vm.heap.inline_value(id, 0))
    } else if header.shape == ShapeId::DICT {
        let atom = last_index_atom(vm);
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        let entry = (dict.len() == 1).then(|| dict.iter().next()).flatten()?;
        let usable = entry.atom == atom && entry.flags.is_writable() && !entry.flags.is_accessor();
        usable.then_some((LastIndex::Entry, entry.value))?
    } else {
        return None;
    };
    let last_index = raw_li.as_f64()?;
    let verdict = protocol(vm);
    if !verdict.has(RegExpProtocol::EXEC) {
        return None;
    }
    let data = *vm.heap.regexps.get_raw(header.payload as u32)?;
    let flags = if data.flags_bits & RegExpData::PARSED != 0 {
        Flags(data.flags_bits as u16)
    } else {
        parse_regexp_flags_from_heap(&vm.heap, data.flags).ok()?
    };
    let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    Some(PlainRx {
        id,
        data,
        flags,
        tracked,
        place,
        last_index_raw: raw_li,
        last_index,
        protocol: verdict,
    })
}

/// Recognizes a RegExp on which a whole operation can run in Rust: nothing shadows the built-in
/// protocol, and `lastIndex` is the only own property and holds a number.
pub(super) fn is_plain(vm: &mut Vm, rx: V) -> bool {
    plain_rx(vm, rx).is_some()
}

pub(super) fn length_of(number: f64) -> u64 {
    if number.is_nan() || number <= 0.0 {
        return 0;
    }
    number.min(MAX_LEN as f64) as u64
}

struct FastRx {
    id: Oid,
    input: Sid,
    data: RegExpData,
    flags: Flags,
    raw_li: V,
    start: u32,
    tracked: bool,
    intrinsic_proto: bool,
}

#[inline(always)]
fn store_inline_li(vm: &mut Vm, id: Oid, current: V, next_index: u32) {
    let next = num(next_index);
    if current.0 != next.0 {
        vm.heap.set_inline_primitive(id, 0, next);
    }
}

#[inline]
fn store_plain_li(vm: &mut Vm, plain: &PlainRx, index: u32) -> R<()> {
    match plain.place {
        LastIndex::Inline0 => {
            store_inline_li(vm, plain.id, plain.last_index_raw, index);
            Ok(())
        }
        place => store_last_index_direct(vm, plain.id, place, plain.last_index_raw, index),
    }
}

fn fast_rx(vm: &mut Vm, rx: V, input_val: V, check_protocol: bool) -> Option<FastRx> {
    let input = input_val.as_string()?;
    let id = rx.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::RegExp
        || header.flags & FLAG_IS_PROTO != 0
        || header.inline_cap == 0
        || Some(header.shape) != vm.heap.regexp_lookups.object_shape
    {
        return None;
    }
    let intrinsic_proto =
        vm.intrinsics.regexp_proto.is_some() && header.proto == vm.intrinsics.regexp_proto;
    if check_protocol && (!intrinsic_proto || !protocol(vm).has(RegExpProtocol::EXEC)) {
        return None;
    }
    let raw_li = vm.heap.inline_value(id, 0);
    let start_u32 = if let Some(int) = raw_li.as_i32() {
        int.max(0) as u32
    } else {
        u32::try_from(length_of(raw_li.as_f64()?)).ok()?
    };
    let &data = vm.heap.regexps.get_raw(header.payload as u32)?;
    if data.flags_bits & RegExpData::PARSED == 0 {
        return None;
    }
    let flags = Flags(data.flags_bits as u16);
    let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let start = if tracked { start_u32 } else { 0 };
    Some(FastRx {
        id,
        input,
        data,
        flags,
        raw_li,
        start,
        tracked,
        intrinsic_proto,
    })
}

/// Fast path for `RegExp.prototype.exec` called from the native shortcut.
/// Returns `Value::EMPTY` for non-plain receivers, non-string inputs, or complex patterns.
pub(crate) fn exec_shortcut(vm: &mut Vm, rx: V, input_val: V) -> R<V> {
    let Some(fast) = fast_rx(vm, rx, input_val, false) else {
        return Ok(V::EMPTY);
    };
    if fast.start > vm.heap.strings.len(fast.input) {
        if fast.tracked {
            store_inline_li(vm, fast.id, fast.raw_li, 0);
        }
        return Ok(V::NULL);
    }
    let out = engine::exec_simple_cached(
        vm,
        fast.id,
        &fast.data,
        fast.flags,
        fast.input,
        fast.start,
        |vm, range, captures| match range {
            None => {
                if fast.tracked {
                    store_inline_li(vm, fast.id, fast.raw_li, 0);
                }
                Ok(V::NULL)
            }
            Some(range) => {
                if fast.tracked {
                    store_inline_li(vm, fast.id, fast.raw_li, range.end as u32);
                }
                if fast.intrinsic_proto {
                    legacy::record_scratch(vm, fast.input, &range, captures);
                }
                build_simple_match_array(vm, fast.input, &range, captures)
            }
        },
    )?;
    Ok(out.unwrap_or(V::EMPTY))
}

/// Fast path for `RegExp.prototype.test` called from the native shortcut.
/// Returns `Value::EMPTY` when `RegExp.prototype.exec` may be overridden or pattern is complex.
pub(crate) fn test_shortcut(vm: &mut Vm, rx: V, input_val: V) -> R<V> {
    let Some(fast) = fast_rx(vm, rx, input_val, true) else {
        return Ok(V::EMPTY);
    };
    if fast.start > vm.heap.strings.len(fast.input) {
        if fast.tracked {
            store_inline_li(vm, fast.id, fast.raw_li, 0);
        }
        return Ok(FALSE);
    }
    let out = engine::exec_simple_cached(
        vm,
        fast.id,
        &fast.data,
        fast.flags,
        fast.input,
        fast.start,
        |vm, range, captures| match range {
            None => {
                if fast.tracked {
                    store_inline_li(vm, fast.id, fast.raw_li, 0);
                }
                Ok(FALSE)
            }
            Some(range) => {
                if fast.tracked {
                    store_inline_li(vm, fast.id, fast.raw_li, range.end as u32);
                }
                legacy::record_scratch(vm, fast.input, &range, captures);
                Ok(TRUE)
            }
        },
    )?;
    Ok(out.unwrap_or(V::EMPTY))
}

pub(super) fn test_plain(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<bool> {
    let start = if plain.tracked {
        length_of(plain.last_index)
    } else {
        0
    };
    let end = if start > u64::from(vm.heap.strings.len(input)) {
        None
    } else {
        engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
            Ok(compiled
                .exec_range_fuel(vm, input, start as u32)?
                .map(|r| r.end))
        })?
    };
    if plain.tracked {
        store_plain_li(vm, &plain, end.unwrap_or(0))?;
    }
    Ok(end.is_some())
}

pub(super) fn exec_plain(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<Option<RegExpMatch>> {
    let start = if plain.tracked {
        length_of(plain.last_index)
    } else {
        0
    };
    if start > u64::from(vm.heap.strings.len(input)) {
        if plain.tracked {
            store_plain_li(vm, &plain, 0)?;
        }
        return Ok(None);
    }
    let matched = engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
        compiled.exec_heap_fuel(vm, input, start as u32)
    })?;
    let Some(matched) = matched else {
        if plain.tracked {
            store_plain_li(vm, &plain, 0)?;
        }
        return Ok(None);
    };
    if plain.tracked {
        store_plain_li(vm, &plain, matched.range.end)?;
    }
    legacy::record_plain(
        vm,
        input,
        matched.range.start..matched.range.end,
        &matched.captures,
    );
    Ok(Some(matched))
}

/// `RegExpBuiltinExec` up to the point where it would build the match array, which most callers
/// never look at.
pub(super) fn exec_raw(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<Option<RegExpMatch>> {
    let id = regexp_id(vm, rx).ok_or_else(|| type_err(BAD))?;
    if let Some((place, raw_li, number)) = last_index(vm, id) {
        let (_, data, flags) = regexp_data(vm, rx)?;
        let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
        let start = if tracked { length_of(number) } else { 0 };
        let matched = if start > u64::from(vm.heap.strings.len(input)) {
            None
        } else {
            engine::with_compiled(vm, id, &data, flags, |vm, compiled| {
                compiled.exec_heap_fuel(vm, input, start as u32)
            })?
        };
        if tracked {
            let next = matched.as_ref().map_or(0, |matched| matched.range.end);
            store_last_index_direct(vm, id, place, raw_li, next)?;
        }
        if let Some(matched) = &matched {
            legacy::record_match_id(vm, id, input, matched);
        }
        return Ok(matched);
    }
    with_roots(vm, |vm| {
        vm.root_temp(rx);
        vm.root_temp(sv(input));
        let last = get_last_index(vm, host, rx)?;
        vm.root_temp(last);
        let start = to_length(vm, host, last)?;
        // Converting `lastIndex` can run a script that recompiles the pattern, so the pattern
        // and the flags are only read now.
        let (_, data, flags) = regexp_data(vm, rx)?;
        let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
        let start = if tracked { start } else { 0 };
        let matched = if start > u64::from(vm.heap.strings.len(input)) {
            None
        } else {
            engine::with_compiled(vm, id, &data, flags, |vm, compiled| {
                compiled.exec_heap_fuel(vm, input, start as u32)
            })?
        };
        if tracked {
            let next = matched.as_ref().map_or(0, |matched| matched.range.end);
            set_li(vm, host, rx, next)?;
        }
        if let Some(matched) = &matched {
            legacy::record_match_id(vm, id, input, matched);
        }
        Ok(matched)
    })
}

fn build_simple_match_array(
    vm: &mut Vm,
    input: Sid,
    range: &Range<usize>,
    captures: &[Option<Range<usize>>],
) -> R<V> {
    let input_value = sv(input);
    let shape = match_shape(vm);
    let proto = vm.intrinsics.array_proto;
    let id = vm.with_root(input_value, |vm| {
        fresh_object(vm, ObjectKind::Array, SlabClass::Class2, shape, proto)
    });
    let slice = |vm: &mut Vm, range: &Range<usize>| {
        let start = range.start as u32;
        let len = range.end.saturating_sub(range.start) as u32;
        sv(vm.heap.strings.slice(input, start, len))
    };
    let mut elements = Vec::with_capacity(1 + captures.len());
    elements.push(slice(vm, range));
    for capture in captures {
        elements.push(
            capture
                .as_ref()
                .map_or(V::UNDEFINED, |range| slice(vm, range)),
        );
    }
    let elements_id = vm.heap.alloc_elements(ElementsKind::PackedValues(elements));
    let start = id.raw() as usize;
    if let Some(cell) = vm.heap.cells.get_mut(start..start + 3) {
        cell[0][1] = u64::from(elements_id.raw());
        cell[2] = [num(range.start as u32).to_bits(), input_value.to_bits()];
    }
    Ok(V::from_object(id))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn exec_to_array_slow(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<V> {
    match exec_raw(vm, host, rx, input)? {
        Some(matched) => build_match_array(vm, host, input, &matched),
        None => Ok(V::NULL),
    }
}

pub(super) fn exec_to_array(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<V> {
    let id = regexp_id(vm, rx).ok_or_else(|| type_err(BAD))?;
    let Some((place, raw_li, number)) = last_index(vm, id) else {
        return exec_to_array_slow(vm, host, rx, input);
    };
    let (_, data, flags) = regexp_data(vm, rx)?;
    let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let start = if tracked { length_of(number) } else { 0 };
    if start > u64::from(vm.heap.strings.len(input)) {
        if tracked {
            store_last_index_direct(vm, id, place, raw_li, 0)?;
        }
        return Ok(V::NULL);
    }
    let mut guard = ScratchGuard::take();
    let outcome = engine::with_compiled(vm, id, &data, flags, |vm, compiled| {
        compiled.exec_simple_fuel(vm, input, start as u32, guard.get_mut())
    })?;
    match outcome {
        engine::SimpleExec::Miss => {
            if tracked {
                store_last_index_direct(vm, id, place, raw_li, 0)?;
            }
            Ok(V::NULL)
        }
        engine::SimpleExec::Hit(range) => {
            if tracked {
                store_last_index_direct(vm, id, place, raw_li, range.end as u32)?;
            }
            let captures = guard.get_mut().captures();
            legacy::record_scratch_id(vm, id, input, &range, captures);
            build_simple_match_array(vm, input, &range, captures)
        }
        engine::SimpleExec::Complex(matched) => {
            let next = matched.as_ref().map_or(0, |matched| matched.range.end);
            if tracked {
                store_last_index_direct(vm, id, place, raw_li, next)?;
            }
            if let Some(matched) = &matched {
                legacy::record_match_id(vm, id, input, matched);
            }
            match matched {
                Some(matched) => build_match_array(vm, host, input, &matched),
                None => Ok(V::NULL),
            }
        }
    }
}

/// Runs a global loop. It stores `lastIndex` once, because the loop ends on a failed match that
/// resets it, and records only the last match for `RegExp.$1` since no script runs in between.
fn exec_all(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<Matches> {
    store_plain_li(vm, &plain, 0)?;
    let found = engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
        compiled.exec_all_fuel(vm, input)
    })?;
    if let Some(last) = found.last() {
        legacy::record_plain(vm, input, last.range.clone(), &last.captures);
    }
    Ok(found)
}

pub(super) fn match_strings(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<V> {
    let found = exec_all(vm, plain, input)?;
    if found.is_empty() {
        return Ok(V::NULL);
    }
    let values = found
        .iter()
        .map(|matched| slice_value(vm, input, &matched.range))
        .collect();
    make_array_owned(vm, values)
}

/// Runs `input.match(rx)` directly when `rx` is a plain RegExp with the built-in symbol
/// method, skipping symbol lookup and JS call dispatch.
pub(crate) fn match_text(vm: &mut Vm, host: H<'_>, rx: V, input: V) -> Option<R<V>> {
    let input = input.as_string()?;
    let plain = plain_rx(vm, rx)?;
    if !plain.protocol.has(RegExpProtocol::MATCH) {
        return None;
    }
    if plain.flags.0 & Flags::GLOBAL != 0 {
        return Some(match_strings(vm, plain, input));
    }
    Some(exec_to_array(vm, host, rx, input))
}

/// `Symbol.search` puts `lastIndex` back when it is done. On a plain RegExp nothing can see it
/// change in between, so it is not written at all.
pub(super) fn search(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<V> {
    let range = engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
        compiled.exec_range_fuel(vm, input, 0)
    })?;
    let Some(range) = range else {
        return Ok(V::from_i32(-1));
    };
    Ok(num(range.start))
}

/// Runs `input.search(rx)` directly when `rx` is a plain RegExp with the built-in symbol
/// method, skipping symbol lookup and JS call dispatch.
pub(crate) fn search_text(vm: &mut Vm, rx: V, input: V) -> Option<R<V>> {
    let input = input.as_string()?;
    let plain = plain_rx(vm, rx)?;
    plain
        .protocol
        .has(RegExpProtocol::SEARCH)
        .then(|| search(vm, plain, input))
}

#[derive(Clone, Copy)]
pub(super) enum Replacement {
    Function(V),
    Template(Sid),
}

pub(super) enum Part {
    Text(Range<u32>),
    Group(usize),
    Named(String),
    Before,
    After,
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn named_part_range(matched: &RegExpMatch, name: &str) -> Option<Range<u32>> {
    matched.named_group_range(name)
}

impl Part {
    fn text<'a>(&self, input: Text<'a>, template: Text<'a>, matched: &RegExpMatch) -> Text<'a> {
        let range = match self {
            Self::Text(range) => return template.range(range),
            Self::Before => Some(0..matched.range.start),
            Self::After => Some(matched.range.end..input.len() as u32),
            Self::Group(group) => matched.group_range(*group),
            Self::Named(name) => named_part_range(matched, name),
        };
        range.map_or(Text::EMPTY, |range| input.range(&range))
    }
}

pub(super) type Parts = SmallVec<[Part; 4]>;

/// Reads the `$` reference at `dollar` and where the template goes on after it. `None` means the
/// dollar sign stands for itself.
fn reference<T: Copy + Into<u16>>(
    t: &[T],
    dollar: usize,
    groups: usize,
    named: bool,
) -> Option<(Part, usize)> {
    let unit = |at: usize| t.get(at).map(|&unit| -> u16 { unit.into() });
    let digit = |at: usize| {
        let unit = unit(at).filter(|unit| (0x30..=0x39).contains(unit))?;
        Some(usize::from(unit - 0x30))
    };
    let after = dollar + 2;
    match unit(dollar + 1)? {
        DOLLAR => Some((Part::Text(dollar as u32..dollar as u32 + 1), after)),
        0x26 => Some((Part::Group(0), after)),
        0x60 => Some((Part::Before, after)),
        0x27 => Some((Part::After, after)),
        0x3C if named => named_reference(t, after),
        _ => {
            let first = digit(dollar + 1)?;
            let both = digit(after).map_or(0, |second| first * 10 + second);
            [(both, after + 1), (first, after)]
                .into_iter()
                .find(|(group, _)| (1..=groups).contains(group))
                .map(|(group, next)| (Part::Group(group), next))
        }
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn named_reference<T: Copy + Into<u16>>(t: &[T], after: usize) -> Option<(Part, usize)> {
    let rest = t[after..].iter().map(|&unit| -> u16 { unit.into() });
    let len = rest.clone().position(|unit| unit == 0x3E)?;
    let units = rest.take(len).collect::<Vec<_>>();
    let name = crate::names::from_units(&units);
    Some((Part::Named(name), after + len + 1))
}

pub(super) fn parts_of<T: Copy + Into<u16>>(template: &[T], groups: usize, named: bool) -> Parts {
    let mut parts = Parts::new();
    let (mut copied, mut at) = (0usize, 0usize);
    let is_dollar = |&unit: &T| unit.into() == DOLLAR;
    while let Some(offset) = template[at..].iter().position(is_dollar) {
        let dollar = at + offset;
        at = dollar + 1;
        let Some((part, next)) = reference(template, dollar, groups, named) else {
            continue;
        };
        parts.push(Part::Text(copied as u32..dollar as u32));
        parts.push(part);
        (copied, at) = (next, next);
    }
    parts.push(Part::Text(copied as u32..template.len() as u32));
    parts
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn invalid_length() -> JsError {
    err(ErrorKind::RangeError, "Invalid string length")
}

/// The result of a replacement. Every piece is copied once, from where it is to where it belongs,
/// and nothing is copied that would make the result too long.
struct Output {
    text: TextBuilder,
    copied: u32,
}

impl Output {
    /// Most replacements change little, so the result is about as long as the input.
    /// Text that is not Latin-1 starts over in another buffer anyway.
    fn for_input(input: Text<'_>) -> Self {
        let text = match input {
            Text::Latin1(bytes) => TextBuilder::with_capacity(bytes.len()),
            Text::Utf16(_) => TextBuilder::default(),
        };
        Self { text, copied: 0 }
    }

    /// A short template can ask for more text than there is memory. The script gets an error then,
    /// where growing the buffer without asking first would end the whole program.
    #[inline]
    fn make_room(&mut self, more: usize) -> R<()> {
        if self.text.len() + more > MAX_STRING_UNITS as usize || !self.text.try_reserve(more) {
            return Err(invalid_length());
        }
        Ok(())
    }

    #[inline]
    fn push(&mut self, text: Text<'_>) -> R<()> {
        // An empty piece of a UTF-16 string would still make the whole result UTF-16.
        // Most templates have some, as they start or end with a reference.
        if text.len() == 0 {
            return Ok(());
        }
        self.make_room(text.len())?;
        self.text.push_text(text);
        Ok(())
    }

    /// Copies the text between the last match and this one, and skips the match.
    /// Without another match, `up_to` is empty and lies at the end of the input.
    #[inline]
    fn keep(&mut self, input: Text<'_>, up_to: &Range<u32>) -> R<()> {
        self.push(input.range(&(self.copied..up_to.start)))?;
        self.copied = up_to.end;
        Ok(())
    }

    #[inline]
    fn push_value(&mut self, vm: &mut Vm, host: H<'_>, value: V) -> R<()> {
        let Some(id) = value.as_string() else {
            return self.push_non_string(vm, host, value);
        };
        self.make_room(vm.heap.strings.len(id) as usize)?;
        self.text.push_string(&vm.heap.strings, id);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn push_non_string(&mut self, vm: &mut Vm, host: H<'_>, value: V) -> R<()> {
        if self.text.push_primitive(&vm.heap.strings, value) {
            return Ok(());
        }
        let id = to_str(vm, host, value)?;
        self.make_room(vm.heap.strings.len(id) as usize)?;
        self.text.push_string(&vm.heap.strings, id);
        Ok(())
    }

    fn finish(mut self, vm: &mut Vm, input: Sid) -> R<V> {
        let end = vm.heap.strings.len(input);
        self.keep(vm.heap.strings.read(input), &(end..end))?;
        Ok(sv(self.text.finish(&mut vm.heap.strings)))
    }
}

fn replacer_args(
    vm: &mut Vm,
    host: H<'_>,
    input: Sid,
    matched: &RegExpMatch,
    args: &mut SmallVec<[V; 8]>,
) -> R<()> {
    args.clear();
    args.push(slice_value(vm, input, &matched.range));
    for capture in &matched.captures {
        let range = capture.as_ref();
        args.push(range.map_or(V::UNDEFINED, |range| slice_value(vm, input, range)));
    }
    args.push(num(matched.range.start));
    args.push(sv(input));
    if !matched.named_groups.is_empty() {
        push_named_arg(vm, host, input, matched, args)?;
    }
    Ok(())
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn push_named_arg(
    vm: &mut Vm,
    host: H<'_>,
    input: Sid,
    matched: &RegExpMatch,
    args: &mut SmallVec<[V; 8]>,
) -> R<()> {
    for &value in args.iter() {
        vm.root_temp(value);
    }
    args.push(named_obj(vm, host, input, matched, false)?);
    Ok(())
}

/// Calls the replacer for every match. All matches are known by then, so it does not matter what
/// the function does to the RegExp.
fn call_replacer(vm: &mut Vm, host: H<'_>, function: V, input: Sid, found: &[RegExpMatch]) -> R<V> {
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        vm.root_temp(function);
        let mut out = Output::for_input(vm.heap.strings.read(input));
        let mut args: SmallVec<[V; 8]> = SmallVec::new();
        with_callback(vm, host, function, V::UNDEFINED, |vm, host, replacer| {
            for matched in found {
                let roots = vm.heap.roots.len();
                replacer_args(vm, host, input, matched, &mut args)?;
                let value = replacer.call_all(vm, host, &args)?;
                vm.root_temp(value);
                out.keep(vm.heap.strings.read(input), &matched.range)?;
                out.push_value(vm, host, value)?;
                vm.heap.roots.truncate(roots);
            }
            Ok(())
        })?;
        out.finish(vm, input)
    })
}

fn expand_latin1(hay: &[u8], insert: &[u8], found: &[RegExpMatch]) -> R<TextBuilder> {
    let mut total = hay.len() as u64 + found.len() as u64 * insert.len() as u64;
    for matched in found {
        total = total.saturating_sub(matched.range.end.saturating_sub(matched.range.start) as u64);
    }
    if total > u64::from(MAX_STRING_UNITS) {
        return Err(invalid_length());
    }
    let mut out = TextBuilder::with_capacity(0);
    if !out.try_reserve(total as usize) {
        return Err(invalid_length());
    }
    let mut copied = 0usize;
    for matched in found {
        let start = (matched.range.start as usize).min(hay.len());
        let end = (matched.range.end as usize).min(hay.len()).max(start);
        out.push_latin1(&hay[copied..start]);
        out.push_latin1(insert);
        copied = end;
    }
    out.push_latin1(&hay[copied..]);
    Ok(out)
}

fn expand(vm: &mut Vm, input: Sid, template: Sid, found: &[RegExpMatch]) -> R<V> {
    let first = found.first();
    let groups = first.map_or(0, |first| first.captures.len());
    let named = first.is_some_and(|first| !first.named_groups.is_empty());
    let (text, template_text) = vm.heap.strings.read_pair(input, template);
    let parts = match template_text {
        Text::Latin1(bytes) => parts_of(bytes, groups, named),
        Text::Utf16(units) => parts_of(units, groups, named),
    };
    let template_len = template_text.len() as u32;
    let no_refs = parts.len() == 1
        && matches!(&parts[0], Part::Text(range) if range.start == 0 && range.end == template_len);
    if no_refs {
        if let (Text::Latin1(hay), Text::Latin1(insert)) = (text, template_text) {
            let out = expand_latin1(hay, insert, found)?;
            return Ok(sv(out.finish(&mut vm.heap.strings)));
        }
        let mut out = Output::for_input(text);
        for matched in found {
            out.keep(text, &matched.range)?;
            out.push(template_text)?;
        }
        return out.finish(vm, input);
    }
    let mut out = Output::for_input(text);
    for matched in found {
        out.keep(text, &matched.range)?;
        for part in &parts {
            out.push(part.text(text, template_text, matched))?;
        }
    }
    out.finish(vm, input)
}

fn is_plain_ascii_literal(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|&b| b < 0x80 && !b"^$\\.*+?()[]{}|".contains(&b))
}

fn finish_literal_miss(
    vm: &mut Vm,
    plain: PlainRx,
    global: bool,
    input: Sid,
    input_len: usize,
) -> R<V> {
    vm.charge_work(input_len as u64)?;
    if global {
        store_plain_li(vm, &plain, 0)?;
    }
    Ok(sv(input))
}

fn finish_literal_hit(
    vm: &mut Vm,
    plain: PlainRx,
    global: bool,
    input: Sid,
    result: Sid,
    last: Range<u32>,
    work: u64,
) -> R<V> {
    vm.charge_work(work)?;
    if global {
        store_plain_li(vm, &plain, 0)?;
    }
    legacy::record_plain(vm, input, last, &[]);
    Ok(sv(result))
}

/// Replaces a plain ASCII literal whose template has no `$`, skipping compilation and match
/// lists while preserving `lastIndex`, fuel accounting, and legacy `RegExp` statics.
fn replace_literal(vm: &mut Vm, plain: PlainRx, input: Sid, template: Sid) -> Option<R<V>> {
    if plain.flags.0 & (Flags::IGNORE_CASE | Flags::STICKY) != 0 {
        return None;
    }
    let global = plain.flags.0 & Flags::GLOBAL != 0;
    let (Some(Text::Latin1(pat)), Some(Text::Latin1(with)), Some(Text::Latin1(haystack))) = (
        vm.heap.strings.text(plain.data.source),
        vm.heap.strings.text(template),
        vm.heap.strings.text(input),
    ) else {
        return None;
    };
    if !is_plain_ascii_literal(pat) || with.contains(&(DOLLAR as u8)) {
        return None;
    }
    let input_len = haystack.len();
    let Some(first) = crate::builtins::string_ops::find_bytes(haystack, pat) else {
        return Some(finish_literal_miss(vm, plain, global, input, input_len));
    };
    let mut out = TextBuilder::with_capacity(input_len);
    let mut from = 0usize;
    let mut pos = first;
    let mut last_start;
    loop {
        let add = (pos - from) + with.len();
        if out.len() as u64 + add as u64 > u64::from(MAX_STRING_UNITS) || !out.try_reserve(add) {
            return Some(Err(invalid_length()));
        }
        out.push_text(Text::Latin1(&haystack[from..pos]));
        out.push_text(Text::Latin1(with));
        last_start = pos;
        from = pos + pat.len();
        if !global {
            break;
        }
        let Some(rel) = crate::builtins::string_ops::find_bytes(&haystack[from..], pat) else {
            break;
        };
        pos = from + rel;
    }
    let tail = &haystack[from..];
    if out.len() as u64 + tail.len() as u64 > u64::from(MAX_STRING_UNITS)
        || !out.try_reserve(tail.len())
    {
        return Some(Err(invalid_length()));
    }
    out.push_text(Text::Latin1(tail));
    let last_end = (last_start + pat.len()) as u32;
    let work = (input_len + out.len()) as u64;
    let result = out.finish(&mut vm.heap.strings);
    Some(finish_literal_hit(
        vm,
        plain,
        global,
        input,
        result,
        last_start as u32..last_end,
        work,
    ))
}

/// The caller keeps the input and the replacement alive.
/// Both are read again after a replacer has run code of the page.
pub(super) fn replace(
    vm: &mut Vm,
    host: H<'_>,
    plain: PlainRx,
    input: Sid,
    replacement: Replacement,
) -> R<V> {
    if let Replacement::Template(template) = replacement
        && let Some(result) = replace_literal(vm, plain, input, template)
    {
        return result;
    }
    let global = plain.flags.0 & Flags::GLOBAL != 0;
    let found: Matches = if global {
        exec_all(vm, plain, input)?
    } else {
        exec_plain(vm, plain, input)?.into_iter().collect()
    };
    if found.is_empty() {
        return Ok(sv(input));
    }
    match replacement {
        Replacement::Function(function) => call_replacer(vm, host, function, input, &found),
        Replacement::Template(template) => expand(vm, input, template, &found),
    }
}

/// Runs `input.replace(rx, value)`, or `replaceAll` if `all` is set, when no script can
/// notice how; `None` leaves the caller to dispatch through `rx`'s methods.
pub(crate) fn replace_text(
    vm: &mut Vm,
    host: H<'_>,
    rx: V,
    [input, value]: [V; 2],
    all: bool,
) -> Option<R<V>> {
    let input = input.as_string()?;
    let replacement = match value.as_string() {
        Some(template) => Replacement::Template(template),
        None => Replacement::Function(Some(value).filter(|&value| is_callable(vm, value))?),
    };
    let plain = plain_rx(vm, rx)?;
    if !plain.protocol.has(RegExpProtocol::REPLACE) {
        return None;
    }
    let global = plain.flags.0 & Flags::GLOBAL != 0;
    (global || !all).then(|| replace(vm, host, plain, input, replacement))
}
