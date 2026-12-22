// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
pub(super) use crate::builtins::regexp_cache::last_index_atom;
use crate::heap::FLAG_IS_PROTO;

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
fn protocol_is_builtin(vm: &mut Vm) -> bool {
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let epoch = vm.heap.shapes.proto_epoch_for(proto);
    if let Some((seen, owner, verdict)) = vm.heap.regexp_lookups.protocol
        && seen == epoch
        && owner == proto
    {
        return verdict;
    }
    let verdict = PROTOCOL.iter().all(|&(name, func)| {
        let atom = vm.atoms.intern(name);
        let entry = dict_of(vm, proto).and_then(|dict| dict.get(atom));
        entry.is_some_and(|entry| is_native(vm, entry.value, func))
    });
    vm.heap.regexp_lookups.protocol = Some((epoch, proto, verdict));
    verdict
}

/// Reads a `lastIndex` that takes no script to read or write. A RegExp that serves as a prototype
/// is left out, because writes to those have to reach the inline caches.
fn last_index(vm: &mut Vm, id: Oid) -> Option<f64> {
    let atom = last_index_atom(vm);
    let is_proto = vm.heap.header(id).flags & FLAG_IS_PROTO != 0;
    // Every RegExp is created with this property and cannot lose it, so it is always the first
    // one, and reading that takes no hashing.
    let entry = dict_of(vm, id).filter(|_| !is_proto)?.iter().next()?;
    let usable = entry.atom == atom && entry.flags.is_writable() && !entry.flags.is_accessor();
    entry.value.as_f64().filter(|_| usable)
}

fn store_last_index(vm: &mut Vm, host: H<'_>, rx: V, direct: bool, index: u32) -> R<()> {
    let atom = last_index_atom(vm);
    if let Some(id) = rx.as_object().filter(|_| direct) {
        let raw = vm.heap.header(id).aux;
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(raw)
            && let Some(entry) = dict.iter_mut().next()
            && entry.atom == atom
        {
            entry.value = num(index);
            return Ok(());
        }
    }
    set_li(vm, host, rx, index)
}

/// Recognizes a RegExp on which a whole operation can run in Rust: nothing shadows the built-in
/// protocol, and `lastIndex` is the only own property and holds a number.
pub(super) fn is_plain(vm: &mut Vm, rx: V) -> bool {
    let Some(id) = regexp_id(vm, rx) else {
        return false;
    };
    vm.heap.proto_of(id) == vm.intrinsics.regexp_proto
        && dict_of(vm, id).is_some_and(|dict| dict.len() == 1)
        && last_index(vm, id).is_some()
        && protocol_is_builtin(vm)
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
    let id = regexp_id(vm, rx).ok_or_else(|| type_err(BAD))?;
    with_roots(vm, |vm| {
        vm.root_temp(rx);
        vm.root_temp(sv(input));
        let direct = last_index(vm, id);
        let start = match direct {
            Some(number) => length_of(number),
            None => {
                let last = get_last_index(vm, host, rx)?;
                vm.root_temp(last);
                to_length(vm, host, last)?
            }
        };
        // Converting `lastIndex` can run a script that recompiles the pattern, so the pattern
        // and the flags are only read now.
        let (_, data, flags) = regexp_data(vm, rx)?;
        let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
        let start = if tracked { start } else { 0 };
        let matched = if start > u64::from(vm.heap.strings.len(input)) {
            None
        } else {
            let compiled = engine::compile_object(vm, id, &data, flags)?;
            compiled.exec_heap_fuel(vm, input, start as u32)?
        };
        if tracked {
            let next = matched.as_ref().map_or(0, |matched| matched.range.end);
            store_last_index(vm, host, rx, direct.is_some(), next)?;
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
    store_last_index(vm, host, rx, true, 0)?;
    let compiled = engine::compile_object(vm, id, &data, flags)?;
    let found = compiled.exec_all_fuel(vm, input)?;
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

/// `Symbol.search` puts `lastIndex` back when it is done. On a plain RegExp nothing can see it
/// change in between, so it is not written at all.
pub(super) fn search(vm: &mut Vm, rx: V, input: Sid) -> R<V> {
    let (id, data, flags) = regexp_data(vm, rx)?;
    let compiled = engine::compile_object(vm, id, &data, flags)?;
    let Some(matched) = compiled.exec_heap_fuel(vm, input, 0)? else {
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
                let named = named_obj(vm, host, input, matched, false)?;
                vm.root_temp(named);
                args.push(named);
            }
            let replaced = vm.call_value(function, this_arg, &args, host)?;
            vm.root_temp(replaced);
            to_str(vm, host, replaced)
        })?;
        let from = text.len();
        push_units(&mut text, &vm.heap.strings.code_units(result))?;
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
    fn build<T: Copy>(&self, input: &[T], text: &[T]) -> R<Vec<T>> {
        let mut out = Vec::with_capacity(input.len());
        let mut copied = 0usize;
        for (index, matched) in self.found.iter().enumerate() {
            let start = matched.range.start as usize;
            push_units(&mut out, &input[copied..start])?;
            copied = matched.range.end as usize;
            let parts = if self.one_part_each {
                &self.parts[index..=index]
            } else {
                self.parts
            };
            for part in parts {
                let group = match part {
                    Part::Text(range) => {
                        push_units(&mut out, &text[range.clone()])?;
                        continue;
                    }
                    Part::Before => Some(0..start as u32),
                    Part::After => Some(matched.range.end..input.len() as u32),
                    Part::Group(group) => matched.group_range(*group),
                    Part::Named(name) => matched.named_group_range(name),
                };
                let range = group.unwrap_or(0..0);
                push_units(&mut out, &input[range.start as usize..range.end as usize])?;
            }
        }
        push_units(&mut out, &input[copied..])?;
        Ok(out)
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
        && let Some(input) = vm.heap.strings.latin1_in_place(input)
    {
        let out = splice.build(input, &text)?;
        return Ok(sv(vm.heap.strings.adopt_latin1(out)));
    }
    let out = splice.build(&vm.heap.strings.code_units(input), &text)?;
    Ok(sv(vm.heap.strings.intern_utf16(&out)))
}
