// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::heap::FLAG_IS_PROTO;

/// Lookups every match would otherwise repeat. They live in the VM because a host can run several
/// realms on one heap, so each answer that depends on a realm names the prototype it is for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RegExpState {
    pub(crate) last_index: Atom,
    match_shape: Option<ShapeId>,
    protocol: Option<(u64, Oid, bool)>,
    pub(super) legacy: Option<(Oid, Oid)>,
}

impl Default for RegExpState {
    fn default() -> Self {
        Self {
            last_index: Atom::INVALID,
            match_shape: None,
            protocol: None,
            legacy: None,
        }
    }
}

/// The lookups behind `exec`, `flags` and `Symbol.match` that scripts can replace or observe.
/// While all of them are built in, skipping them changes nothing a script can see.
const PROTOCOL: [(&str, NFn); 10] = [
    ("exec", regexp_exec),
    ("flags", regexp_flags_get),
    ("hasIndices", regexp_has_indices_get),
    ("global", regexp_global_get),
    ("ignoreCase", regexp_ignore_case_get),
    ("multiline", regexp_multiline_get),
    ("dotAll", regexp_dot_all_get),
    ("unicode", regexp_unicode_get),
    ("unicodeSets", regexp_unicode_sets_get),
    ("sticky", regexp_sticky_get),
];

pub(super) fn last_index_atom(vm: &mut Vm) -> Atom {
    if vm.regexp.last_index.is_invalid() {
        vm.regexp.last_index = vm.atoms.intern("lastIndex");
    }
    vm.regexp.last_index
}

pub(super) fn match_shape(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.regexp.match_shape {
        return shape;
    }
    let mut shape = ShapeId::DENSE_ARRAY;
    for name in ["index", "input", "groups"] {
        let atom = vm.atoms.intern(name);
        shape = vm.heap.shapes.transition(shape, atom, PFlags::DEFAULT);
    }
    vm.regexp.match_shape = Some(shape);
    shape
}

fn own_property(vm: &Vm, id: Oid, atom: Atom) -> Option<(Home, PFlags, V)> {
    let header = vm.heap.header(id);
    if header.shape == ShapeId::DICT {
        let entry = vm.heap.dicts.get_raw(header.aux)?.get(atom)?;
        return Some((Home::Dict, entry.flags, entry.value));
    }
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    let value = crate::vm::read_own_slot(vm, id, header, slot.offset);
    Some((Home::Slot(slot.offset), slot.flags, value))
}

fn is_native(vm: &Vm, value: V, func: NFn) -> bool {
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

fn verify_protocol(vm: &mut Vm, proto: Oid) -> bool {
    let last_index = last_index_atom(vm);
    let parent = vm.heap.proto_of(proto);
    if parent != vm.intrinsics.object_proto
        || [Some(proto), parent]
            .into_iter()
            .flatten()
            .any(|id| own_property(vm, id, last_index).is_some())
    {
        return false;
    }
    PROTOCOL.iter().all(|&(name, func)| {
        let atom = vm.atoms.intern(name);
        own_property(vm, proto, atom).is_some_and(|(_, _, value)| is_native(vm, value, func))
    })
}

/// Every write to a prototype moves the epoch that inline caches depend on, so the prototype is
/// walked again only after something changed.
fn protocol_is_builtin(vm: &mut Vm) -> bool {
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let epoch = vm.heap.shapes.global_proto_epoch();
    if let Some((seen, owner, verdict)) = vm.regexp.protocol
        && seen == epoch
        && owner == proto
    {
        return verdict;
    }
    let verdict = verify_protocol(vm, proto);
    vm.regexp.protocol = Some((epoch, proto, verdict));
    verdict
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Home {
    Absent,
    Dict,
    Slot(u16),
}

/// A `lastIndex` that can be read and written without running script. It may be absent, because
/// a literal only gets the property on its first write.
#[derive(Clone, Copy)]
pub(super) struct LastIndex {
    home: Home,
    pub(super) value: f64,
}

pub(super) fn last_index(vm: &mut Vm, id: Oid) -> Option<LastIndex> {
    let atom = last_index_atom(vm);
    let header = vm.heap.header(id);
    if header.flags & FLAG_IS_PROTO != 0 {
        return None;
    }
    let Some((home, flags, value)) = own_property(vm, id, atom) else {
        let inherits_nothing = header.proto == vm.intrinsics.regexp_proto
            && header.is_extensible()
            && protocol_is_builtin(vm);
        return inherits_nothing.then_some(LastIndex {
            home: Home::Absent,
            value: 0.0,
        });
    };
    if flags.is_accessor() || !flags.is_writable() {
        return None;
    }
    let value = value.as_f64()?;
    Some(LastIndex { home, value })
}

pub(super) fn store_last_index(
    vm: &mut Vm,
    host: H<'_>,
    rx: V,
    seen: Option<LastIndex>,
    index: u32,
) -> R<()> {
    let atom = last_index_atom(vm);
    let (Some(id), Some(seen)) = (rx.as_object(), seen) else {
        return set_li(vm, host, rx, index);
    };
    match seen.home {
        Home::Absent => set_li(vm, host, rx, index),
        Home::Slot(offset) => crate::vm::write_own_slot(vm, id, offset, num(index)),
        Home::Dict => {
            let aux = vm.heap.header(id).aux;
            let dict = vm.heap.dicts.get_raw_mut(aux);
            if let Some(entry) = dict.and_then(|dict| dict.get_mut(atom)) {
                entry.value = num(index);
            }
            Ok(())
        }
    }
}

/// Recognizes a RegExp on which a whole operation can run in Rust: nothing shadows the built-in
/// protocol, and `lastIndex` holds a plain number.
pub(super) fn plain(vm: &mut Vm, rx: V) -> Option<LastIndex> {
    let id = regexp_id(vm, rx)?;
    let header = vm.heap.header(id);
    if header.proto != vm.intrinsics.regexp_proto {
        return None;
    }
    let own = if header.shape == ShapeId::DICT {
        vm.heap.dicts.get_raw(header.aux)?.len()
    } else {
        usize::from(vm.heap.shapes.shape(header.shape)?.prop_count())
    };
    let seen = last_index(vm, id)?;
    let expected = usize::from(seen.home != Home::Absent);
    (own == expected && protocol_is_builtin(vm)).then_some(seen)
}

fn is_tracked(flags: Flags) -> bool {
    flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0
}

pub(super) fn length_of(number: f64) -> u64 {
    if number.is_nan() || number <= 0.0 {
        return 0;
    }
    number.min(MAX_LEN as f64) as u64
}

/// `RegExpBuiltinExec` up to the point where it would build the match array, which most callers
/// never look at.
pub(super) fn exec_raw(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<Option<RegExpMatch>> {
    let (id, data, flags) = regexp_data(vm, rx)?;
    let tracked = is_tracked(flags);
    with_roots(vm, |vm| {
        vm.root_temp(rx);
        vm.root_temp(sv(input));
        vm.root_temp(sv(data.source));
        let seen = last_index(vm, id);
        let start = match seen {
            Some(seen) => length_of(seen.value),
            None => {
                let last = get_last_index(vm, host, rx)?;
                vm.root_temp(last);
                to_length(vm, last)?
            }
        };
        let start = if tracked { start } else { 0 };
        let matched = if start > u64::from(vm.heap.strings.len(input)) {
            None
        } else {
            let compiled = engine::compile_object(vm, id, data.source, flags)?;
            compiled.exec_heap(&mut vm.heap, input, start as u32)
        };
        if tracked {
            let next = matched.as_ref().map_or(0, |matched| matched.range.end);
            store_last_index(vm, host, rx, seen, next)?;
        }
        if let Some(matched) = &matched {
            legacy::record_match(vm, rx, input, matched);
        }
        Ok(matched)
    })
}

/// Runs a global loop. It stores `lastIndex` once, because the loop ends on a failed match that
/// resets it, and records only the last match for `RegExp.$1` since no script runs in between.
fn exec_all(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<Vec<RegExpMatch>> {
    let (id, data, flags) = regexp_data(vm, rx)?;
    set_li(vm, host, rx, 0)?;
    let compiled = engine::compile_object(vm, id, data.source, flags)?;
    let found = compiled.exec_all(&mut vm.heap, input);
    if let Some(last) = found.last() {
        legacy::record_match(vm, rx, input, last);
    }
    Ok(found)
}

pub(super) fn match_strings(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<V> {
    let found = exec_all(vm, host, rx, input)?;
    if found.is_empty() {
        return Ok(V::NULL);
    }
    let whole = found.iter();
    let values = whole.map(|matched| slice_value(vm, input, &matched.range));
    let values = values.collect();
    make_array_owned(vm, values)
}

pub(super) fn search(vm: &mut Vm, host: H<'_>, rx: V, seen: LastIndex, input: Sid) -> R<V> {
    let (id, data, flags) = regexp_data(vm, rx)?;
    let compiled = engine::compile_object(vm, id, data.source, flags)?;
    let matched = compiled.exec_heap(&mut vm.heap, input, 0);
    if seen.home == Home::Absent && is_tracked(flags) {
        set_li(vm, host, rx, 0)?;
    }
    let Some(matched) = matched else {
        return Ok(V::from_i32(-1));
    };
    legacy::record_match(vm, rx, input, &matched);
    Ok(num(matched.range.start))
}

enum Part {
    Text(Range<usize>),
    Group(usize),
    Named(String),
    Before,
    After,
}

/// Reads the `$` reference at `dollar` and where the template goes on after it. `None` means the
/// dollar sign stands for itself.
fn reference(t: &[u16], dollar: usize, groups: usize, named: bool) -> Option<(Part, usize)> {
    let digit = |at: usize| {
        let unit = t.get(at).filter(|unit| (0x30..=0x39).contains(*unit))?;
        Some(usize::from(unit - 0x30))
    };
    let after = dollar + 2;
    match *t.get(dollar + 1)? {
        DOLLAR => Some((Part::Text(dollar..dollar + 1), after)),
        0x26 => Some((Part::Group(0), after)),
        0x60 => Some((Part::Before, after)),
        0x27 => Some((Part::After, after)),
        0x3C if named => {
            let len = t[after..].iter().position(|&unit| unit == 0x3E)?;
            let name = String::from_utf16_lossy(&t[after..after + len]);
            Some((Part::Named(name), after + len + 1))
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

fn template_parts(template: &[u16], groups: usize, named: bool) -> Vec<Part> {
    let mut parts = Vec::new();
    let (mut copied, mut at) = (0usize, 0usize);
    while let Some(offset) = template[at..].iter().position(|&unit| unit == DOLLAR) {
        let dollar = at + offset;
        at = dollar + 1;
        let Some((part, next)) = reference(template, dollar, groups, named) else {
            continue;
        };
        parts.push(Part::Text(copied..dollar));
        parts.push(part);
        (copied, at) = (next, next);
    }
    parts.push(Part::Text(copied..template.len()));
    parts
}

/// Calls the replacer for every match and gathers its results in one buffer, so that the output
/// is assembled the same way as for a template.
fn call_replacer(
    vm: &mut Vm,
    host: H<'_>,
    function: V,
    input: Sid,
    found: &[RegExpMatch],
) -> R<(Vec<u16>, Vec<Part>)> {
    let this_arg = replacement_this(vm, function);
    let mut text = Vec::new();
    let mut parts = Vec::with_capacity(found.len());
    for matched in found {
        let result = with_roots(vm, |vm| {
            let mut args = Vec::with_capacity(matched.captures.len() + 4);
            args.push(slice_value(vm, input, &matched.range));
            for capture in &matched.captures {
                let range = capture.as_ref();
                args.push(range.map_or(V::UNDEFINED, |range| slice_value(vm, input, range)));
            }
            args.push(num(matched.range.start));
            args.push(sv(input));
            for &value in &args {
                vm.root_temp(value);
            }
            if !matched.named_groups.is_empty() {
                args.push(named_obj(vm, input, matched, false)?);
            }
            let replaced = vm.call_value(function, this_arg, &args, host)?;
            vm.root_temp(replaced);
            to_str(vm, replaced)
        })?;
        let from = text.len();
        text.extend_from_slice(&vm.heap.strings.code_units(result));
        parts.push(Part::Text(from..text.len()));
    }
    Ok((text, parts))
}

struct Splice<'a> {
    found: &'a [RegExpMatch],
    parts: &'a [Part],
    one_part_each: bool,
}

impl Splice<'_> {
    fn build<T: Copy>(&self, input: &[T], text: &[T]) -> Vec<T> {
        let mut out = Vec::with_capacity(input.len());
        let mut copied = 0usize;
        for (index, matched) in self.found.iter().enumerate() {
            let start = matched.range.start as usize;
            out.extend_from_slice(&input[copied..start]);
            copied = matched.range.end as usize;
            let parts = if self.one_part_each {
                &self.parts[index..=index]
            } else {
                self.parts
            };
            for part in parts {
                let group = match part {
                    Part::Text(range) => {
                        out.extend_from_slice(&text[range.clone()]);
                        continue;
                    }
                    Part::Before => Some(0..start as u32),
                    Part::After => Some(matched.range.end..input.len() as u32),
                    Part::Group(group) => matched.group_range(*group),
                    Part::Named(name) => matched.named_group_range(name),
                };
                let range = group.unwrap_or(0..0);
                out.extend_from_slice(&input[range.start as usize..range.end as usize]);
            }
        }
        out.extend_from_slice(&input[copied..]);
        out
    }
}

pub(super) fn replace(
    vm: &mut Vm,
    host: H<'_>,
    rx: V,
    input: Sid,
    function: Option<V>,
    template: Vec<u16>,
) -> R<V> {
    let global = regexp_data(vm, rx)?.2.0 & Flags::GLOBAL != 0;
    let found = if global {
        exec_all(vm, host, rx, input)?
    } else {
        exec_raw(vm, host, rx, input)?.into_iter().collect()
    };
    let Some(first) = found.first() else {
        return Ok(sv(input));
    };
    let (text, parts) = match function {
        Some(function) => call_replacer(vm, host, function, input, &found)?,
        None => {
            let named = !first.named_groups.is_empty();
            let parts = template_parts(&template, first.captures.len(), named);
            (template, parts)
        }
    };
    let splice = Splice {
        found: &found,
        parts: &parts,
        one_part_each: function.is_some(),
    };
    let narrow: Option<Vec<u8>> = text.iter().map(|&unit| u8::try_from(unit).ok()).collect();
    if let Some(text) = narrow
        && let Some(input) = vm.heap.strings.as_latin1(input)
    {
        let out = splice.build(input, &text);
        return Ok(sv(vm.heap.strings.intern_latin1(&out)));
    }
    let out = splice.build(&vm.heap.strings.code_units(input), &text);
    Ok(sv(vm.heap.strings.intern_utf16(&out)))
}
