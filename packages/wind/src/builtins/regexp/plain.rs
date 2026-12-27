// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use super::engine::Matches;
use super::fast_exec::build_simple_match_array;
use super::literal;
use super::*;
use crate::builtins::regexp_cache::regexp_shape;
pub(super) use crate::builtins::regexp_cache::last_index_atom;
use crate::heap::{FLAG_IS_PROTO, RegExpProtocol};
use crate::string::{MAX_STRING_UNITS, SHORT_ASCII, StringArena, Text, TextBuilder};
use crate::vm::property::{read_own_slot, write_own_slot};
use crate::vm::{Callback, with_callback_dyn};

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
#[inline(always)]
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
    protocol_slow(vm, proto, epoch)
}

/// Whether `proto` owns `name` as a native function, optionally allowing an accessor.
#[optimize(size)]
fn proto_native(vm: &mut Vm, proto: Oid, name: &str, func: NFn, allow_accessor: bool) -> bool {
    let atom = vm.atoms.intern(name);
    crate::builtins::object::own_entry(vm, proto, atom).is_some_and(|entry| {
        (allow_accessor || !entry.flags.is_accessor()) && is_native(vm, entry.value, func)
    })
}

/// Whether `proto` owns `symbol` as a data native function.
#[optimize(size)]
fn symbol_native(vm: &mut Vm, proto: Oid, symbol: SymbolId, func: NFn) -> bool {
    let atom = Atom::from_symbol(symbol);
    crate::builtins::object::own_entry(vm, proto, atom)
        .is_some_and(|entry| !entry.flags.is_accessor() && is_native(vm, entry.value, func))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn protocol_slow(vm: &mut Vm, proto: Oid, epoch: u32) -> RegExpProtocol {
    // The lookups behind `exec`, `flags` and the flag getters that scripts can replace or
    // observe. While all of them are built in, skipping them changes nothing a script can see.
    let exec = proto_native(vm, proto, "exec", regexp_exec, false)
        && proto_native(vm, proto, "flags", regexp_flags_get, true)
        && FLAG_GETTERS
            .iter()
            .all(|&(name, func)| proto_native(vm, proto, name, func, true));
    let mut bits = 0u8;
    if exec {
        bits |= RegExpProtocol::EXEC;
    }
    if proto_native(vm, proto, "test", regexp_test, false) {
        bits |= RegExpProtocol::TEST;
    }
    let match_sym = symbol_native(vm, proto, SYMBOL_MATCH, regexp_match);
    bits |= u8::from(match_sym) * RegExpProtocol::MATCH;
    if match_sym && symbol_native(vm, proto, SYMBOL_REPLACE, regexp_replace) {
        bits |= RegExpProtocol::REPLACE;
    }
    if symbol_native(vm, proto, SYMBOL_SEARCH, regexp_search) {
        bits |= RegExpProtocol::SEARCH;
    }
    if symbol_native(vm, proto, SYMBOL_SPLIT, regexp_split) {
        bits |= RegExpProtocol::SPLIT;
    }
    if symbol_native(vm, proto, SYMBOL_MATCH_ALL, regexp_match_all) {
        bits |= RegExpProtocol::MATCH_ALL;
    }
    let verdict = RegExpProtocol::from_bits(bits);
    vm.heap.regexp_lookups.protocol = Some((epoch, proto, verdict));
    verdict
}

/// Where `lastIndex` is, if it takes no script to read or write it. A RegExp that serves as a
/// prototype is left out, because writes to those have to reach the inline caches.
#[derive(Clone, Copy)]
pub(super) enum LastIndex {
    Inline0,
    Slot(u16),
    Entry,
}

#[derive(Clone, Copy)]
pub(super) struct PlainRx {
    pub(super) id: Oid,
    pub(super) data: RegExpData,
    pub(super) flags: Flags,
    pub(super) place: LastIndex,
    pub(super) last_index_raw: V,
    pub(super) last_index: f64,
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

pub(super) fn store_last_index_direct(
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
    let data = header.regexp_data();
    let flags = Flags(data.flags_bits);
    Some(PlainRx {
        id,
        data,
        flags,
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

#[inline(always)]
pub(super) fn store_inline_li(vm: &mut Vm, id: Oid, current: V, next_index: u32) {
    let next = num(next_index);
    if current.0 != next.0 {
        vm.heap.set_inline_primitive(id, 0, next);
    }
}

/// Runs a compiled plain match, bounds-checking and updating `lastIndex` when sticky or global.
#[inline]
fn plain_tracked<T>(
    vm: &mut Vm,
    plain: PlainRx,
    input: Sid,
    run: impl FnOnce(&mut Vm, &engine::CompiledPattern, u32) -> R<Option<T>>,
    end: impl Fn(&T) -> u32,
) -> R<Option<T>> {
    let tracked = plain.flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
    let start = if tracked {
        length_of(plain.last_index)
    } else {
        0
    };
    let found = if start > u64::from(vm.heap.strings.len(input)) {
        None
    } else {
        engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
            run(vm, compiled, start as u32)
        })?
    };
    if tracked {
        let next = found.as_ref().map_or(0, &end);
        store_last_index_direct(vm, plain.id, plain.place, plain.last_index_raw, next)?;
    }
    Ok(found)
}

/// Runs one compiled match from `start`, after the bounds check shared by all callers.
fn run_heap(
    vm: &mut Vm,
    id: Oid,
    data: &RegExpData,
    flags: Flags,
    input: Sid,
    start: u64,
) -> R<Option<RegExpMatch>> {
    if start > u64::from(vm.heap.strings.len(input)) {
        return Ok(None);
    }
    engine::with_compiled(vm, id, data, flags, |vm, compiled| {
        compiled.exec_heap_fuel(vm, input, start as u32)
    })
}

/// Records legacy `RegExp.$1..$9` only when the receiver still has the built-in prototype.
fn record_proto_captures(vm: &mut Vm, id: Oid, input: Sid, matched: Option<&RegExpMatch>) {
    if let Some(matched) = matched
        && vm.heap.proto_of(id) == vm.intrinsics.regexp_proto
    {
        legacy::record_captures(
            vm,
            input,
            (matched.range.start, matched.range.end),
            legacy::CaptureSpans::U32(&matched.captures),
        );
    }
}

pub(super) fn test_plain(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<bool> {
    let found = plain_tracked(
        vm,
        plain,
        input,
        |vm, compiled, start| compiled.exec_range_fuel(vm, input, start),
        |range| range.end,
    )?;
    Ok(found.is_some())
}

pub(super) fn exec_plain(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<Option<RegExpMatch>> {
    let matched = plain_tracked(
        vm,
        plain,
        input,
        |vm, compiled, start| compiled.exec_heap_fuel(vm, input, start),
        |matched| matched.range.end,
    )?;
    record_proto_captures(vm, plain.id, input, matched.as_ref());
    Ok(matched)
}

/// `RegExpBuiltinExec` up to the point where it would build the match array, which most callers
/// never look at.
pub(super) fn exec_raw(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<Option<RegExpMatch>> {
    let id = regexp_id(vm, rx).ok_or_else(|| type_err(BAD))?;
    if let Some((place, raw_li, number)) = last_index(vm, id) {
        let (_, data, flags) = regexp_data(vm, rx)?;
        let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
        let start = if tracked { length_of(number) } else { 0 };
        let matched = run_heap(vm, id, &data, flags, input, start)?;
        if tracked {
            let next = matched.as_ref().map_or(0, |matched| matched.range.end);
            store_last_index_direct(vm, id, place, raw_li, next)?;
        }
        record_proto_captures(vm, id, input, matched.as_ref());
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
        let matched = run_heap(vm, id, &data, flags, input, start)?;
        if tracked {
            let next = matched.as_ref().map_or(0, |matched| matched.range.end);
            set_li(vm, host, rx, next)?;
        }
        record_proto_captures(vm, id, input, matched.as_ref());
        Ok(matched)
    })
}

pub(super) fn exec_to_array(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<V> {
    let id = regexp_id(vm, rx).ok_or_else(|| type_err(BAD))?;
    if let Some((place, raw_li, number)) = last_index(vm, id) {
        let (_, data, flags) = regexp_data(vm, rx)?;
        let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
        if let Some(value) =
            exec_simple_array(vm, id, place, raw_li, tracked, input, number, &data, flags)?
        {
            return Ok(value);
        }
    }
    match exec_raw(vm, host, rx, input)? {
        Some(matched) => build_match_array(vm, host, input, &matched),
        None => Ok(V::NULL),
    }
}

/// Runs a single plain match without allocating `RegExpMatch`, updating `lastIndex` when
/// sticky or global and recording legacy statics through `exec_range_fuel`.
fn exec_range_plain(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<Option<Range<u32>>> {
    plain_tracked(
        vm,
        plain,
        input,
        |vm, compiled, start| compiled.exec_range_fuel(vm, input, start),
        |range| range.end,
    )
}

/// Runs a global loop. It stores `lastIndex` once, because the loop ends on a failed match that
/// resets it, and records only the last match for `RegExp.$1` since no script runs in between.
fn exec_all_global(
    vm: &mut Vm,
    plain: PlainRx,
    input: Sid,
    ranges_only: bool,
) -> R<engine::GlobalMatches> {
    store_last_index_direct(vm, plain.id, plain.place, plain.last_index_raw, 0)?;
    engine::with_compiled(vm, plain.id, &plain.data, plain.flags, |vm, compiled| {
        compiled.exec_all_global_fuel(vm, input, ranges_only)
    })
}

fn template_is_plain(strings: &mut StringArena, template: Sid) -> bool {
    match strings.read(template) {
        Text::Latin1(bytes) => !bytes.contains(&b'$'),
        Text::Utf16(units) => !units.contains(&DOLLAR),
        Text::Wide(wide) => !wide.iter().any(|unit| unit == DOLLAR),
    }
}

/// The value a match result holds for a capture range: a slice of the input or `undefined`.
pub(super) fn capture_value(vm: &mut Vm, input: Sid, capture: &Option<Range<u32>>) -> V {
    capture
        .as_ref()
        .map_or(V::UNDEFINED, |range| slice_value(vm, input, range))
}

pub(super) fn match_strings(vm: &mut Vm, plain: PlainRx, input: Sid) -> R<V> {
    let found = exec_all_global(vm, plain, input, true)?;
    match_array(vm, input, found)
}

/// Turns global matches into the array `Symbol.match` returns, or `null` when none matched.
fn match_array(vm: &mut Vm, input: Sid, found: engine::GlobalMatches) -> R<V> {
    let values: Vec<V> = match found {
        engine::GlobalMatches::Empty => return Ok(V::NULL),
        engine::GlobalMatches::Ranges(ranges) => ranges
            .iter()
            .map(|range| slice_value(vm, input, range))
            .collect(),
        engine::GlobalMatches::Full(found) => found
            .iter()
            .map(|matched| slice_value(vm, input, &matched.range))
            .collect(),
    };
    make_array_owned(vm, values)
}

/// Simple-match flow for the plain `exec` array path: bounds check, `lastIndex` update,
/// legacy statics and the packed match array. `None` asks the caller to run its fallback.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_simple_array(
    vm: &mut Vm,
    id: Oid,
    place: LastIndex,
    raw_li: V,
    tracked: bool,
    input: Sid,
    number: f64,
    data: &RegExpData,
    flags: Flags,
) -> R<Option<V>> {
    let start = if tracked { length_of(number) } else { 0 };
    if start > u64::from(vm.heap.strings.len(input)) {
        if tracked {
            store_last_index_direct(vm, id, place, raw_li, 0)?;
        }
        return Ok(Some(V::NULL));
    }
    engine::exec_simple_cached(
        vm,
        id,
        data,
        flags,
        input,
        start as u32,
        |vm, range, captures| {
            if tracked {
                let next = range.as_ref().map_or(0, |range| range.end as u32);
                store_last_index_direct(vm, id, place, raw_li, next)?;
            }
            let Some(range) = range else {
                return Ok(V::NULL);
            };
            if vm.heap.proto_of(id) == vm.intrinsics.regexp_proto {
                legacy::record_captures(
                    vm,
                    input,
                    (range.start as u32, range.end as u32),
                    legacy::CaptureSpans::Usize(captures),
                );
            }
            let packed = (range.start as u64) | ((range.end as u64) << 32);
            Ok(build_simple_match_array(vm, input, packed, captures))
        },
    )
}

/// Looks up the plain fast path for a string builtin when the built-in method `bit` is intact.
pub(super) fn fast_plain_rx(vm: &mut Vm, rx: V, bit: u8) -> Option<PlainRx> {
    let plain = plain_rx(vm, rx)?;
    plain.protocol.has(bit).then_some(plain)
}

/// Looks up the plain fast path for a string builtin: a string input and a plain RegExp whose
/// built-in method `bit` is intact.
pub(super) fn fast_plain(vm: &mut Vm, rx: V, input: V, bit: u8) -> Option<(PlainRx, Sid)> {
    let input = input.as_string()?;
    Some((fast_plain_rx(vm, rx, bit)?, input))
}

/// Runs `input.match(rx)` directly when `rx` is a plain RegExp with the built-in symbol
/// method, skipping symbol lookup and JS call dispatch.
pub(crate) fn match_text(vm: &mut Vm, host: H<'_>, rx: V, input: V) -> Option<R<V>> {
    let (plain, input) = fast_plain(vm, rx, input, RegExpProtocol::MATCH)?;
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
    let (plain, input) = fast_plain(vm, rx, input, RegExpProtocol::SEARCH)?;
    Some(search(vm, plain, input))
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

impl Part {
    fn text<'a>(&self, input: Text<'a>, template: Text<'a>, matched: &RegExpMatch) -> Text<'a> {
        let range = match self {
            Self::Text(range) => return template.range(range),
            Self::Before => Some(0..matched.range.start),
            Self::After => Some(matched.range.end..input.len() as u32),
            Self::Group(group) => matched.group_range(*group),
            Self::Named(name) => matched.named_group_range(name),
        };
        range.map_or(Text::EMPTY, |range| input.range(&range))
    }
}

pub(super) type Parts = SmallVec<[Part; 4]>;

#[derive(Clone, Copy)]
pub(super) enum Units<'a> {
    Bytes(&'a [u8]),
    Wide(&'a [u16]),
}

impl Units<'_> {
    fn len(self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Wide(units) => units.len(),
        }
    }

    fn get(self, at: usize) -> Option<u16> {
        match self {
            Self::Bytes(bytes) => bytes.get(at).copied().map(u16::from),
            Self::Wide(units) => units.get(at).copied(),
        }
    }

    fn dollar_from(self, at: usize) -> Option<usize> {
        match self {
            Self::Bytes(bytes) => bytes[at..].iter().position(|&unit| unit == DOLLAR as u8),
            Self::Wide(units) => units[at..].iter().position(|&unit| unit == DOLLAR),
        }
    }
}

/// Reads the `$` reference at `dollar` and where the template goes on after it. `None` means the
/// dollar sign stands for itself.
#[optimize(size)]
fn reference(t: Units<'_>, dollar: usize, groups: usize, named: bool) -> Option<(Part, usize)> {
    let unit = |at: usize| t.get(at);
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
        0x3C if named => {
            let mut units = Vec::new();
            let mut next = after;
            loop {
                let unit = t.get(next)?;
                if unit == 0x3E {
                    break;
                }
                units.push(unit);
                next += 1;
            }
            let name = crate::names::from_units(&units);
            Some((Part::Named(name), next + 1))
        }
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

#[optimize(size)]
pub(super) fn parts_of(template: Units<'_>, groups: usize, named: bool) -> Parts {
    let mut parts = Parts::new();
    let (mut copied, mut at) = (0usize, 0usize);
    while let Some(offset) = template.dollar_from(at) {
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
            Text::Utf16(_) | Text::Wide(_) => TextBuilder::default(),
        };
        Self { text, copied: 0 }
    }

    /// A short template can ask for more text than there is memory. The script gets an error then,
    /// where growing the buffer without asking first would end the whole program.
    fn make_room(&mut self, more: usize) -> R<()> {
        if self.text.len() + more > MAX_STRING_UNITS as usize || !self.text.try_reserve(more) {
            return Err(err(ErrorKind::RangeError, "Invalid string length"));
        }
        Ok(())
    }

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
    fn keep(&mut self, input: Text<'_>, up_to: &Range<u32>) -> R<()> {
        self.push(input.range(&(self.copied..up_to.start)))?;
        self.copied = up_to.end;
        Ok(())
    }

    fn push_value(&mut self, vm: &mut Vm, host: H<'_>, value: V) -> R<()> {
        let id = match value.as_string() {
            Some(id) => id,
            None if self.text.push_primitive(&vm.heap.strings, value) => return Ok(()),
            None => to_str(vm, host, value)?,
        };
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

/// Byte output that stays on the stack while short and spills to a `Vec` up to `limit`.
pub(super) struct OutBuf {
    stack: [u8; 64],
    len: usize,
    heap: Vec<u8>,
    spilled: bool,
    limit: usize,
}

impl OutBuf {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            stack: [0u8; 64],
            len: 0,
            heap: Vec::new(),
            spilled: false,
            limit,
        }
    }

    /// Starts spilled with `hint` reserved, so an oversized result fails before any work.
    pub(super) fn with_hint(hint: usize, limit: usize) -> Option<Self> {
        let mut buf = Self::new(limit);
        if hint > buf.stack.len() {
            if hint > limit || buf.heap.try_reserve(hint).is_err() {
                return None;
            }
            buf.spilled = true;
        }
        Some(buf)
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// Appends `bytes`; `false` when that would pass the limit or memory is short.
    pub(super) fn push(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let total = self.len.saturating_add(bytes.len());
        if total > self.limit {
            return false;
        }
        if !self.spilled && total <= self.stack.len() {
            self.stack[self.len..total].copy_from_slice(bytes);
            self.len = total;
            return true;
        }
        if !self.spilled {
            let initial = total.max(256).min(self.limit);
            if self.heap.try_reserve(initial).is_err() {
                return false;
            }
            self.heap.extend_from_slice(&self.stack[..self.len]);
            self.spilled = true;
        }
        if self.heap.capacity() < total {
            let target = total
                .max(self.heap.capacity().saturating_mul(2))
                .min(self.limit);
            let additional = target.saturating_sub(self.heap.len());
            if self.heap.try_reserve(additional).is_err() {
                return false;
            }
        }
        self.heap.extend_from_slice(bytes);
        self.len = total;
        true
    }

    pub(super) fn finish(self, strings: &mut StringArena, known_ascii: bool) -> Sid {
        let out: &[u8] = if self.spilled {
            &self.heap
        } else {
            &self.stack[..self.len]
        };
        if out.len() <= SHORT_ASCII {
            if known_ascii || out.is_ascii() {
                let mut short = [0u8; SHORT_ASCII];
                short[..out.len()].copy_from_slice(out);
                return strings.alloc_short_ascii(short, out.len() as u8);
            }
            return strings.intern_latin1(out);
        }
        if self.spilled {
            if known_ascii {
                strings.adopt_latin1_chunk(self.heap, true)
            } else {
                strings.adopt_latin1(self.heap)
            }
        } else if known_ascii {
            strings.adopt_latin1_chunk(self.stack[..self.len].to_vec(), true)
        } else {
            strings.intern_latin1(&self.stack[..self.len])
        }
    }
}

#[optimize(size)]
fn replacer_args(
    vm: &mut Vm,
    host: H<'_>,
    input: Sid,
    matched: &RegExpMatch,
) -> R<SmallVec<[V; 8]>> {
    let mut args = SmallVec::new();
    args.push(slice_value(vm, input, &matched.range));
    for capture in &matched.captures {
        args.push(capture_value(vm, input, capture));
    }
    args.push(num(matched.range.start));
    args.push(sv(input));
    if !matched.named_groups.is_empty() {
        for &value in &args {
            vm.root_temp(value);
        }
        args.push(named_obj(vm, host, input, matched, false)?);
    }
    Ok(args)
}

/// Calls the replacer for every item, keeping the output builder alive across calls.
#[optimize(size)]
fn call_replacer_each<T>(
    vm: &mut Vm,
    host: H<'_>,
    function: V,
    input: Sid,
    items: &[T],
    mut replace: impl FnMut(&mut Vm, H<'_>, &Callback, Sid, &T, &mut Output) -> R<()>,
) -> R<V> {
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        vm.root_temp(function);
        let mut out = Output::for_input(vm.heap.strings.read(input));
        with_callback_dyn(
            vm,
            host,
            function,
            V::UNDEFINED,
            &mut |vm, host, replacer| {
                for item in items {
                    let roots = vm.heap.roots.len();
                    replace(vm, host, replacer, input, item, &mut out)?;
                    vm.heap.roots.truncate(roots);
                }
                Ok(())
            },
        )?;
        out.finish(vm, input)
    })
}

/// Calls the replacer for every match. All matches are known by then, so it does not matter what
/// the function does to the RegExp.
fn call_replacer(vm: &mut Vm, host: H<'_>, function: V, input: Sid, found: &[RegExpMatch]) -> R<V> {
    call_replacer_each(
        vm,
        host,
        function,
        input,
        found,
        |vm, host, replacer, input, matched, out| {
            let args = replacer_args(vm, host, input, matched)?;
            let value = replacer.call_all(vm, host, &args)?;
            vm.root_temp(value);
            out.keep(vm.heap.strings.read(input), &matched.range)?;
            out.push_value(vm, host, value)
        },
    )
}

/// Calls the replacer for every capture-free range, rooting each match slice before the call.
fn call_replacer_ranges(
    vm: &mut Vm,
    host: H<'_>,
    function: V,
    input: Sid,
    ranges: &[Range<u32>],
) -> R<V> {
    call_replacer_each(
        vm,
        host,
        function,
        input,
        ranges,
        |vm, host, replacer, input, range, out| {
            let slice = vm
                .heap
                .strings
                .slice_match_cached(input, range.start, range.end);
            let slice_val = sv(slice);
            vm.root_temp(slice_val);
            let value = replacer.call(vm, host, &[slice_val, num(range.start), sv(input)])?;
            vm.root_temp(value);
            out.keep(vm.heap.strings.read(input), range)?;
            out.push_value(vm, host, value)
        },
    )
}

#[optimize(size)]
fn template_parts(template: Text<'_>, groups: usize, named: bool) -> Parts {
    match template {
        Text::Latin1(bytes) => parts_of(Units::Bytes(bytes), groups, named),
        Text::Utf16(units) => parts_of(Units::Wide(units), groups, named),
        Text::Wide(wide) => parts_of(Units::Wide(&wide.to_vec()), groups, named),
    }
}

#[optimize(size)]
fn expand(vm: &mut Vm, input: Sid, template: Sid, found: &[RegExpMatch]) -> R<V> {
    let first = found.first();
    let groups = first.map_or(0, |first| first.captures.len());
    let named = first.is_some_and(|first| !first.named_groups.is_empty());
    let (text, template) = vm.heap.strings.read_pair(input, template);
    let parts = template_parts(template, groups, named);
    let mut out = Output::for_input(text);
    for matched in found {
        out.keep(text, &matched.range)?;
        for part in &parts {
            out.push(part.text(text, template, matched))?;
        }
    }
    out.finish(vm, input)
}

/// Above this size, fall back to `TextBuilder` so multi-megabyte replacements stay chunked
/// into 512 KiB ropes instead of one contiguous buffer.
const PLAIN_REPLACE_FLAT_MAX: usize = 256 * 1024;

/// Expands a `$`-free template across matched ranges in one exact Latin-1 buffer, skipping
/// `parts_of`, per-match `try_reserve`, and `from_utf8` on ASCII results.
#[inline(never)]
#[optimize(size)]
fn expand_plain_ranges(vm: &mut Vm, input: Sid, template: Sid, ranges: &[Range<u32>]) -> R<V> {
    let both_ascii = vm.heap.strings.is_ascii(input) && vm.heap.strings.is_ascii(template);
    if let (Text::Latin1(in_bytes), Text::Latin1(tpl_bytes)) =
        vm.heap.strings.read_pair(input, template)
    {
        let mut matched_len = 0usize;
        for range in ranges {
            matched_len += (range.end - range.start) as usize;
        }
        let added = ranges.len().saturating_mul(tpl_bytes.len());
        let total = in_bytes
            .len()
            .saturating_sub(matched_len)
            .saturating_add(added);
        if total > MAX_STRING_UNITS as usize {
            return Err(err(ErrorKind::RangeError, "Invalid string length"));
        }
        if total > PLAIN_REPLACE_FLAT_MAX {
            return expand_ranges(vm, input, template, ranges);
        }
        let mut buf = Vec::new();
        if buf.try_reserve_exact(total).is_err() {
            return Err(err(ErrorKind::RangeError, "Invalid string length"));
        }
        let mut copied = 0usize;
        for range in ranges {
            buf.extend_from_slice(&in_bytes[copied..range.start as usize]);
            if !tpl_bytes.is_empty() {
                buf.extend_from_slice(tpl_bytes);
            }
            copied = range.end as usize;
        }
        buf.extend_from_slice(&in_bytes[copied..]);
        let id = if both_ascii {
            vm.heap.strings.adopt_latin1_chunk(buf, true)
        } else {
            vm.heap.strings.adopt_latin1(buf)
        };
        return Ok(sv(id));
    }
    expand_ranges(vm, input, template, ranges)
}

/// Expands a template for capture-free ranges without building `RegExpMatch` values.
/// Parses template references once and appends each match range in order.
#[inline(never)]
#[optimize(size)]
fn expand_ranges(vm: &mut Vm, input: Sid, template: Sid, ranges: &[Range<u32>]) -> R<V> {
    let (text, template) = vm.heap.strings.read_pair(input, template);
    let parts = template_parts(template, 0, false);
    let mut out = Output::for_input(text);
    for matched in ranges {
        out.keep(text, matched)?;
        for part in &parts {
            match part {
                Part::Text(range) => out.push(template.range(range))?,
                Part::Group(0) => out.push(text.range(matched))?,
                Part::Before => out.push(text.range(&(0..matched.start)))?,
                Part::After => out.push(text.range(&(matched.end..text.len() as u32)))?,
                Part::Group(_) | Part::Named(_) => {}
            }
        }
    }
    out.finish(vm, input)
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
        && let Some(result) = literal::replace_literal(vm, plain, input, template)
    {
        return result;
    }
    replace_complex(vm, host, plain, input, replacement)
}

#[inline(never)]
#[optimize(size)]
fn replace_complex(
    vm: &mut Vm,
    host: H<'_>,
    plain: PlainRx,
    input: Sid,
    replacement: Replacement,
) -> R<V> {
    let global = plain.flags.0 & Flags::GLOBAL != 0;
    if global {
        let ranges_only = matches!(
            replacement,
            Replacement::Template(t) if template_is_plain(&mut vm.heap.strings, t)
        );
        return match exec_all_global(vm, plain, input, ranges_only)? {
            engine::GlobalMatches::Empty => Ok(sv(input)),
            engine::GlobalMatches::Ranges(ranges) => match replacement {
                Replacement::Function(function) => {
                    call_replacer_ranges(vm, host, function, input, &ranges)
                }
                Replacement::Template(template) => {
                    if ranges_only {
                        expand_plain_ranges(vm, input, template, &ranges)
                    } else {
                        expand_ranges(vm, input, template, &ranges)
                    }
                }
            },
            engine::GlobalMatches::Full(found) => match replacement {
                Replacement::Function(function) => call_replacer(vm, host, function, input, &found),
                Replacement::Template(template) => expand(vm, input, template, &found),
            },
        };
    }
    if let Replacement::Template(template) = replacement
        && template_is_plain(&mut vm.heap.strings, template)
    {
        return match exec_range_plain(vm, plain, input)? {
            None => Ok(sv(input)),
            Some(range) => expand_plain_ranges(vm, input, template, &[range]),
        };
    }
    let found: Matches = exec_plain(vm, plain, input)?.into_iter().collect();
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
    let replacement = match value.as_string() {
        Some(template) => Replacement::Template(template),
        None => Replacement::Function(Some(value).filter(|&value| is_callable(vm, value))?),
    };
    let (plain, input) = fast_plain(vm, rx, input, RegExpProtocol::REPLACE)?;
    let global = plain.flags.0 & Flags::GLOBAL != 0;
    (global || !all).then(|| replace(vm, host, plain, input, replacement))
}
