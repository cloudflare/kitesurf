// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp-aware string methods, string iterators, Annex B HTML, and URI globals.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use crate::atom::Atom;
use crate::builtins::regexp_cache::{
    self, CompiledRegExp, RegExpCache, RegExpMatch, advance_string_index as advance,
    escape_regexp_pattern_units as escape_pat,
};
use crate::builtins::uri;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, Heap, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::parser::RegExpFlags;
use crate::value::{ShapeId, StringId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm, ops};

use super::string_ops;
use super::{SYMBOL_ITERATOR, this_string_id, to_length, to_uint32};
use crate::builtins::{
    FALSE, R, TRUE, arg, err, fresh_object, global_fn, make_array_owned, method, set_prop, to_num,
    to_str, with_roots,
};

const SOURCE: &str = "\u{0}ksStringSource";
const FLAGS: &str = "\u{0}ksStringFlags";
const INPUT: &str = "\u{0}ksStringInput";
const INDEX: &str = "\u{0}ksStringIndex";
const TARGET: &str = "\u{0}ksStringTarget";
const DONE: &str = "\u{0}ksStringDone";

thread_local! {
    static REGEX_CACHE: RefCell<RegExpCache> = RefCell::new(RegExpCache::new());
}

fn sv(id: StringId) -> Value {
    Value::from_string(id)
}

fn vnum(n: u32) -> Value {
    Value::from_number(f64::from(n))
}

fn terr(msg: &str) -> JsError {
    err(ErrorKind::TypeError, msg)
}

fn rarg(source: StringId, flags: RegExpFlags) -> RegexArg {
    RegexArg::new(None, source, flags)
}

#[derive(Clone, Copy)]
struct RegexArg {
    object: Option<Value>,
    source: StringId,
    flags: RegExpFlags,
}

impl RegexArg {
    fn new(object: Option<Value>, source: StringId, flags: RegExpFlags) -> Self {
        Self {
            object,
            source,
            flags,
        }
    }
}

fn is_global(flags: RegExpFlags) -> bool {
    flags.0 & RegExpFlags::GLOBAL != 0
}

const UNICODE_MASK: u16 = RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS;

fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let h = vm.heap.header(id);
    matches!(h.kind, ObjectKind::Closure | ObjectKind::NativeFn)
        || (h.kind == ObjectKind::Host && h.flags & FLAG_CALLABLE != 0)
}

fn compile_re(units: &[u16], flags: RegExpFlags) -> R<Rc<CompiledRegExp>> {
    REGEX_CACHE.with(|cache| cache.borrow_mut().compile(units, flags))
}

fn regex_obj(vm: &Vm, value: Value) -> R<Option<RegexArg>> {
    let Some(id) = value
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::RegExp)
    else {
        return Ok(None);
    };
    let payload = vm.heap.header(id).payload as u32;
    let data = vm
        .heap
        .regexps
        .get_raw(payload)
        .copied()
        .ok_or_else(|| terr("invalid RegExp object"))?;
    let flags = regexp_cache::parse_regexp_flags_from_heap(&vm.heap, data.flags)?;
    Ok(Some(RegexArg::new(Some(value), data.source, flags)))
}

fn regex_arg(vm: &mut Vm, value: Value, empty: bool, flags: RegExpFlags) -> R<RegexArg> {
    if let Some(found) = regex_obj(vm, value)? {
        return Ok(found);
    }
    let source = if empty && value.is_undefined() {
        StringId::EMPTY
    } else {
        to_str(vm, value)?
    };
    Ok(rarg(source, flags))
}

fn exec_at(vm: &mut Vm, arg: &RegexArg, input: StringId, start: u32) -> R<Option<RegExpMatch>> {
    let compiled = compile_re(&vm.heap.strings.code_units(arg.source), arg.flags)?;
    Ok(compiled.exec_heap(&mut vm.heap, input, start))
}

fn fget(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value, name: &str) -> R<Value> {
    let atom = vm.atoms.intern(name);
    crate::vm::get_property(vm, host, target, atom)
}

fn fset(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, t: Value, n: &str, v: Value) -> R<()> {
    let atom = vm.atoms.intern(n);
    crate::vm::set_property(vm, host, t, atom, v, false)?;
    Ok(())
}

fn exec_re(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    arg: &RegexArg,
    input: StringId,
) -> R<Option<RegExpMatch>> {
    let Some(object) = arg.object else {
        return exec_at(vm, arg, input, 0);
    };
    if !is_global(arg.flags) && arg.flags.0 & RegExpFlags::STICKY == 0 {
        return exec_at(vm, arg, input, 0);
    }
    let last_index = fget(vm, host, object, "lastIndex")?;
    let start = to_length(vm, last_index)? as u32;
    let matched = exec_at(vm, arg, input, start)?;
    let end = matched.as_ref().map_or(0, |m| m.range.end);
    fset(vm, host, object, "lastIndex", vnum(end))?;
    Ok(matched)
}

fn reset_re(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, arg: &RegexArg) -> R<()> {
    let Some(object) = arg.object else {
        return Ok(());
    };
    fset(vm, host, object, "lastIndex", vnum(0))
}

fn slice_range(heap: &mut Heap, input: StringId, range: &Range<u32>) -> Value {
    if range.start >= range.end {
        return sv(StringId::EMPTY);
    }
    sv(heap
        .strings
        .slice(input, range.start, range.end - range.start))
}

fn blank(vm: &mut Vm) -> Value {
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    Value::from_object(id)
}

fn named_groups_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    matched: &RegExpMatch,
) -> R<Value> {
    if matched.named_groups.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            None,
        );
        let groups = Value::from_object(id);
        vm.root_temp(groups);
        for (name, capture) in matched.named_groups.iter() {
            let range = matched.group_range(*capture as usize);
            let value = range.map_or(Value::UNDEFINED, |r| slice_range(&mut vm.heap, input, &r));
            set_prop(vm, &mut *host, groups, name, value);
        }
        Ok(groups)
    })
}

fn build_match(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    matched: &RegExpMatch,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        let mut values = Vec::with_capacity(matched.captures.len() + 1);
        values.push(slice_range(&mut vm.heap, input, &matched.range));
        for capture in &matched.captures {
            let value = capture
                .as_ref()
                .map_or(Value::UNDEFINED, |r| slice_range(&mut vm.heap, input, r));
            values.push(value);
        }
        let array = make_array_owned(vm, values)?;
        vm.root_temp(array);
        let h = &mut *host;
        let start = vnum(matched.range.start);
        set_prop(vm, h, array, "index", start);
        set_prop(vm, h, array, "input", sv(input));
        let groups = named_groups_object(vm, h, input, matched)?;
        vm.root_temp(groups);
        set_prop(vm, h, array, "groups", groups);
        Ok(array)
    })
}

fn s_match(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let input = this_string_id(vm, this)?;
    let arg = regex_arg(vm, arg(args, 0), true, RegExpFlags(0))?;
    if !is_global(arg.flags) {
        let Some(matched) = exec_re(vm, host, &arg, input)? else {
            return Ok(Value::NULL);
        };
        return build_match(vm, host, input, &matched);
    }
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        let units = vm.heap.strings.code_units(input);
        let unicode = arg.flags.0 & UNICODE_MASK != 0;
        let mut ranges: Vec<Range<u32>> = Vec::new();
        let mut cursor = 0u32;
        while cursor <= units.len() as u32 {
            let Some(matched) = exec_at(vm, &arg, input, cursor)? else {
                break;
            };
            let range = matched.range;
            cursor = if range.is_empty() {
                advance(&units, range.end, unicode)
            } else {
                range.end
            };
            ranges.push(range);
        }
        reset_re(vm, &mut *host, &arg)?;
        if ranges.is_empty() {
            return Ok(Value::NULL);
        }
        let values = ranges
            .iter()
            .map(|r| slice_range(&mut vm.heap, input, r))
            .collect();
        make_array_owned(vm, values)
    })
}

fn s_search(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let input = this_string_id(vm, this)?;
    let arg = regex_arg(vm, arg(args, 0), true, RegExpFlags(0))?;
    let matched = exec_at(vm, &arg, input, 0)?;
    Ok(Value::from_i32(
        matched.map_or(-1, |m| m.range.start as i32),
    ))
}

fn iter_result(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, done: bool) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let object = blank(vm);
        vm.root_temp(object);
        set_prop(vm, &mut *host, object, "value", value);
        set_prop(
            vm,
            &mut *host,
            object,
            "done",
            if done { TRUE } else { FALSE },
        );
        Ok(object)
    })
}

fn sym_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    symbol: SymbolId,
    func: NativeFnPtr,
) {
    let atom = Atom::from_symbol(symbol);
    let native = vm.register_native(atom, func);
    let _ = crate::vm::set_property(vm, host, target, atom, native, false);
}

fn new_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    next: NativeFnPtr,
    props: &[(&str, Value)],
) -> R<Value> {
    with_roots(vm, |vm| {
        for &(_, value) in props {
            vm.root_temp(value);
        }
        let object = blank(vm);
        vm.root_temp(object);
        let h = &mut *host;
        for &(name, value) in props {
            set_prop(vm, h, object, name, value);
        }
        method(vm, h, object, "next", next);
        Ok(object)
    })
}

fn to_index(vm: &mut Vm, value: Value) -> R<u32> {
    Ok(to_num(vm, value)?.max(0.0).min(f64::from(u32::MAX)) as u32)
}

fn s_iter(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let input = this_string_id(vm, this)?;
    new_iter(
        vm,
        host,
        s_iter_next,
        &[(TARGET, sv(input)), (INDEX, vnum(0))],
    )
}

fn s_iter_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let _ = this
        .as_object()
        .ok_or_else(|| terr("bad iterator receiver"))?;
    let input = fget(vm, host, this, TARGET)?
        .as_string()
        .ok_or_else(|| terr("invalid String iterator"))?;
    let index_value = fget(vm, host, this, INDEX)?;
    let index = to_index(vm, index_value)?;
    let len = vm.heap.strings.len(input);
    if index >= len {
        return iter_result(vm, host, Value::UNDEFINED, true);
    }
    let units = vm.heap.strings.code_units(input);
    let end = (index as usize).saturating_add(2);
    let pair = units.get(index as usize..end).unwrap_or_default();
    let lead = pair.first().is_some_and(|&u| u & 0xFC00 == 0xD800);
    let take = if lead && pair.get(1).is_some_and(|&u| u & 0xFC00 == 0xDC00) {
        2
    } else {
        1
    };
    let piece = slice_range(&mut vm.heap, input, &(index..index + take));
    with_roots(vm, |vm| {
        vm.root_temp(piece);
        let h = &mut *host;
        fset(vm, h, this, INDEX, vnum(index + take))?;
        iter_result(vm, h, piece, false)
    })
}

fn ma_new(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, input: StringId, arg: &RegexArg) -> R<Value> {
    let props = [
        (SOURCE, sv(arg.source)),
        (FLAGS, Value::from_i32(i32::from(arg.flags.0))),
        (INPUT, sv(input)),
        (INDEX, vnum(0)),
        (DONE, FALSE),
    ];
    new_iter(vm, host, ma_next, &props)
}

fn ma_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let _ = this
        .as_object()
        .ok_or_else(|| terr("bad iterator receiver"))?;
    if fget(vm, host, this, DONE)? == TRUE {
        return iter_result(vm, host, Value::UNDEFINED, true);
    }
    let source = fget(vm, host, this, SOURCE)?
        .as_string()
        .ok_or_else(|| terr("invalid matchAll iterator"))?;
    let flags_value = fget(vm, host, this, FLAGS)?;
    let flags = RegExpFlags(ops::to_int32(vm, flags_value)? as u16);
    let input = fget(vm, host, this, INPUT)?
        .as_string()
        .ok_or_else(|| terr("invalid matchAll iterator"))?;
    let index_value = fget(vm, host, this, INDEX)?;
    let index = to_index(vm, index_value)?;
    let arg = rarg(source, flags);
    let Some(matched) = exec_at(vm, &arg, input, index)? else {
        fset(vm, host, this, DONE, TRUE)?;
        return iter_result(vm, host, Value::UNDEFINED, true);
    };
    let units = vm.heap.strings.code_units(input);
    let next = if matched.range.is_empty() {
        advance(&units, matched.range.end, flags.0 & UNICODE_MASK != 0)
    } else {
        matched.range.end
    };
    let array = build_match(vm, &mut *host, input, &matched)?;
    with_roots(vm, |vm| {
        vm.root_temp(array);
        let h = &mut *host;
        fset(vm, h, this, INDEX, vnum(next))?;
        iter_result(vm, h, array, false)
    })
}

fn s_match_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let input = this_string_id(vm, this)?;
    let flags = RegExpFlags(RegExpFlags::GLOBAL);
    let arg = regex_arg(vm, arg(args, 0), true, flags)?;
    if !is_global(arg.flags) {
        return Err(terr("matchAll requires a global RegExp"));
    }
    ma_new(vm, host, input, &arg)
}

enum Replacement {
    Function(Value),
    Template(Vec<u16>),
}

fn prepare_re(vm: &mut Vm, value: Value) -> R<Replacement> {
    if is_callable(vm, value) {
        return Ok(Replacement::Function(value));
    }
    let id = to_str(vm, value)?;
    Ok(Replacement::Template(vm.heap.strings.code_units(id)))
}

fn push_range(out: &mut Vec<u16>, input: &[u16], range: &Range<u32>) {
    let start = (range.start as usize).min(input.len());
    let end = (range.end as usize).min(input.len());
    if start < end {
        out.extend_from_slice(&input[start..end]);
    }
}

fn expand_tmpl(template: &[u16], input: &[u16], matched: &RegExpMatch, out: &mut Vec<u16>) {
    let mut index = 0usize;
    while index < template.len() {
        let unit = template[index];
        if unit != u16::from(b'$') || index + 1 == template.len() {
            out.push(unit);
            index += 1;
            continue;
        }
        let next = template[index + 1];
        let mut consumed = 1usize;
        match next {
            0x24 => {
                out.push(0x24);
                consumed = 2;
            }
            0x26 => {
                push_range(out, input, &matched.range);
                consumed = 2;
            }
            0x60 => {
                let prefix = (matched.range.start as usize).min(input.len());
                out.extend_from_slice(&input[..prefix]);
                consumed = 2;
            }
            0x27 => {
                let suffix = (matched.range.end as usize).min(input.len());
                out.extend_from_slice(&input[suffix..]);
                consumed = 2;
            }
            0x3C => {
                if !matched.named_groups.is_empty()
                    && let Some(rel) = template[index + 2..]
                        .iter()
                        .position(|&unit| unit == u16::from(b'>'))
                {
                    let name = String::from_utf16_lossy(&template[index + 2..index + 2 + rel]);
                    if let Some(range) = matched.named_group_range(&name) {
                        push_range(out, input, &range);
                    }
                    consumed = 2 + rel + 1;
                } else {
                    out.push(0x24);
                }
            }
            0x30..=0x39 => {
                let first = usize::from(next - 0x30);
                let two = template
                    .get(index + 2)
                    .filter(|&&s| (0x30..=0x39).contains(&s))
                    .map(|&s| first * 10 + usize::from(s - 0x30));
                let (capture, digits) = match two {
                    Some(v) if v > 0 && v <= matched.captures.len() => (v, 2),
                    _ => (first, 1),
                };
                if capture > 0 && capture <= matched.captures.len() {
                    if let Some(Some(range)) = matched.captures.get(capture - 1) {
                        push_range(out, input, range);
                    }
                    consumed = 1 + digits;
                } else {
                    out.push(0x24);
                }
            }
            _ => out.push(0x24),
        }
        index += consumed;
    }
}

fn call_repl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    replacer: Value,
    input: StringId,
    matched: &RegExpMatch,
) -> R<StringId> {
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        vm.root_temp(replacer);
        let mut args = Vec::with_capacity(matched.captures.len() + 5);
        let whole = slice_range(&mut vm.heap, input, &matched.range);
        vm.root_temp(whole);
        args.push(whole);
        for capture in &matched.captures {
            let value = capture
                .as_ref()
                .map_or(Value::UNDEFINED, |r| slice_range(&mut vm.heap, input, r));
            vm.root_temp(value);
            args.push(value);
        }
        if !matched.named_groups.is_empty() {
            let groups = named_groups_object(vm, &mut *host, input, matched)?;
            vm.root_temp(groups);
            args.push(groups);
        }
        args.push(vnum(matched.range.start));
        let input_value = sv(input);
        vm.root_temp(input_value);
        args.push(input_value);
        let result = vm.call_value(replacer, Value::UNDEFINED, &args, &mut *host)?;
        to_str(vm, result)
    })
}

fn apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    repl: &Replacement,
    input: StringId,
    units: &[u16],
    m: &RegExpMatch,
    out: &mut Vec<u16>,
) -> R<()> {
    match repl {
        Replacement::Function(f) => {
            let id = call_repl(vm, host, *f, input, m)?;
            out.extend_from_slice(&vm.heap.strings.code_units(id));
        }
        Replacement::Template(template) => expand_tmpl(template, units, m, out),
    }
    Ok(())
}

fn intern_units(heap: &mut Heap, units: &[u16]) -> R<StringId> {
    if units.len() > u32::MAX as usize {
        return Err(err(ErrorKind::RangeError, "Invalid string length"));
    }
    Ok(heap.strings.intern_utf16(units))
}

fn replace_re(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    arg: &RegexArg,
    repl: &Replacement,
    global: bool,
) -> R<StringId> {
    let units = vm.heap.strings.code_units(input);
    let mut out = Vec::new();
    if !global {
        let Some(m) = exec_re(vm, host, arg, input)? else {
            return Ok(input);
        };
        out.extend_from_slice(&units[..m.range.start as usize]);
        apply(vm, host, repl, input, &units, &m, &mut out)?;
        out.extend_from_slice(&units[m.range.end as usize..]);
        return intern_units(&mut vm.heap, &out);
    }
    reset_re(vm, host, arg)?;
    let (mut last_end, mut cursor, len) = (0usize, 0usize, units.len());
    while cursor <= len {
        let Some(m) = exec_at(vm, arg, input, cursor as u32)? else {
            break;
        };
        let (start, end) = (m.range.start as usize, m.range.end as usize);
        out.extend_from_slice(&units[last_end..start]);
        apply(vm, host, repl, input, &units, &m, &mut out)?;
        last_end = end;
        cursor = if start == end {
            advance(&units, m.range.end, arg.flags.0 & UNICODE_MASK != 0) as usize
        } else {
            end
        };
    }
    out.extend_from_slice(&units[last_end..]);
    reset_re(vm, host, arg)?;
    intern_units(&mut vm.heap, &out)
}

fn run_replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    search: Value,
    repl: &Replacement,
    all: bool,
) -> R<StringId> {
    if let Some(found) = regex_obj(vm, search)? {
        let global = is_global(found.flags) || all;
        return replace_re(vm, host, input, &found, repl, global);
    }
    let pattern = to_str(vm, search)?;
    let units = vm.heap.strings.code_units(pattern);
    let escaped = escape_pat(&units);
    let source = vm.heap.strings.intern_utf16(&escaped);
    replace_re(vm, host, input, &rarg(source, RegExpFlags(0)), repl, all)
}

fn do_replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    all: bool,
) -> R<Value> {
    let input = this_string_id(vm, this)?;
    let search = arg(args, 0);
    if all
        && let Some(found) = regex_obj(vm, search)?
        && !is_global(found.flags)
    {
        return Err(terr("replaceAll requires a global RegExp"));
    }
    let repl = prepare_re(vm, arg(args, 1))?;
    with_roots(vm, |vm| {
        vm.root_temp(sv(input));
        if let Replacement::Function(f) = &repl {
            vm.root_temp(*f);
        }
        let result = run_replace(vm, &mut *host, input, search, &repl, all)?;
        Ok(sv(result))
    })
}

fn s_replace(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    do_replace(vm, host, this, args, false)
}

fn s_replace_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, t: Value, a: &[Value]) -> R<Value> {
    do_replace(vm, host, t, a, true)
}

fn regex_split(vm: &mut Vm, arg: &RegexArg, input: StringId, limit: usize) -> R<Value> {
    if limit == 0 {
        return make_array_owned(vm, Vec::new());
    }
    let units = vm.heap.strings.code_units(input);
    let len = units.len();
    if len == 0 {
        let empty_match = exec_at(vm, arg, input, 0)?.is_some();
        let values = if empty_match {
            Vec::new()
        } else {
            vec![sv(input)]
        };
        return make_array_owned(vm, values);
    }
    let unicode = arg.flags.0 & UNICODE_MASK != 0;
    let mut pieces: Vec<Value> = Vec::new();
    let (mut p, mut q) = (0usize, 0usize);
    while q < len {
        let Some(matched) = exec_at(vm, arg, input, q as u32)? else {
            if arg.flags.0 & RegExpFlags::STICKY == 0 {
                break;
            }
            q = advance(&units, q as u32, unicode) as usize;
            continue;
        };
        let end = matched.range.end as usize;
        if end == p {
            q = advance(&units, q as u32, unicode) as usize;
            continue;
        }
        let start = matched.range.start as usize;
        pieces.push(slice_range(&mut vm.heap, input, &(p as u32..start as u32)));
        if pieces.len() == limit {
            return make_array_owned(vm, pieces);
        }
        (p, q) = (end, end);
        for capture in &matched.captures {
            let value = capture
                .as_ref()
                .map_or(Value::UNDEFINED, |r| slice_range(&mut vm.heap, input, r));
            pieces.push(value);
            if pieces.len() == limit {
                return make_array_owned(vm, pieces);
            }
        }
    }
    if pieces.len() < limit {
        pieces.push(slice_range(&mut vm.heap, input, &(p as u32..len as u32)));
    }
    make_array_owned(vm, pieces)
}

fn s_split(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let input = this_string_id(vm, this)?;
    let limit = if arg(args, 1).is_undefined() {
        u32::MAX
    } else {
        to_uint32(vm, arg(args, 1))?
    };
    if limit == 0 {
        return make_array_owned(vm, Vec::new());
    }
    let separator = arg(args, 0);
    if separator.is_undefined() {
        return make_array_owned(vm, vec![sv(input)]);
    }
    if let Some(found) = regex_obj(vm, separator)? {
        return regex_split(vm, &found, input, limit as usize);
    }
    let separator_id = to_str(vm, separator)?;
    let parts = string_ops::split_str(&mut vm.heap, input, Some(separator_id), limit as usize);
    let values = parts.into_iter().map(sv).collect();
    make_array_owned(vm, values)
}

macro_rules! uri_global {
    ($name:ident, $func:path) => {
        fn $name(vm: &mut Vm, _h: &mut dyn HostHooks<Vm>, _t: Value, args: &[Value]) -> R<Value> {
            let id = to_str(vm, arg(args, 0))?;
            let result = $func(&mut vm.heap, id)?;
            Ok(Value::from_string(result))
        }
    };
}

uri_global!(g_encode_uri, uri::encode_uri_id);
uri_global!(g_encode_comp, uri::encode_uri_component_id);
uri_global!(g_decode_uri, uri::decode_uri_id);
uri_global!(g_decode_comp, uri::decode_uri_component_id);

pub(super) fn install_extra(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: Value) {
    let methods: &[(&str, NativeFnPtr)] = &[
        ("match", s_match),
        ("matchAll", s_match_all),
        ("replace", s_replace),
        ("replaceAll", s_replace_all),
        ("search", s_search),
        ("split", s_split),
    ];
    for &(name, func) in methods {
        method(vm, host, proto, name, func);
    }
    sym_method(vm, host, proto, SYMBOL_ITERATOR, s_iter);
    let _ = global_fn(vm, "encodeURI", g_encode_uri);
    let _ = global_fn(vm, "encodeURIComponent", g_encode_comp);
    let _ = global_fn(vm, "decodeURI", g_decode_uri);
    let _ = global_fn(vm, "decodeURIComponent", g_decode_comp);
}

#[cfg(test)]
mod tests {
    use super::super::SYMBOL_ITERATOR;
    use super::super::test_util::{TestEnv, err_kind};
    use crate::atom::Atom;
    use crate::error::ErrorKind;
    use crate::value::Value;

    #[test]
    fn regexp_replace_split_match_and_iterators() {
        let mut env = TestEnv::new();
        env.cases(&[
            ("'aa'.match(/a/g)[0] + 'ab'.match(/a(b)/)[1]", "ab"),
            ("'2026-12'.replace(/(\\d{4})-(\\d{2})/, '$2/$1')", "12/2026"),
        ]);
        assert_eq!(err_kind("'aaa'.replaceAll(/a/, 'b')"), ErrorKind::TypeError);
        assert_eq!(err_kind("'a1'.matchAll(/(\\d)/)"), ErrorKind::TypeError);
        let atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let text = Value::from_string(env.vm.heap.strings.intern_str("a😀"));
        let method = crate::vm::get_property(&mut env.vm, &mut env.host, text, atom).unwrap();
        let iter = env.vm.call_value(method, text, &[], &mut env.host).unwrap();
        let next_atom = env.vm.atoms.intern("next");
        let next = crate::vm::get_property(&mut env.vm, &mut env.host, iter, next_atom).unwrap();
        let result = env.vm.call_value(next, iter, &[], &mut env.host).unwrap();
        let value_atom = env.vm.atoms.intern("value");
        let value =
            crate::vm::get_property(&mut env.vm, &mut env.host, result, value_atom).unwrap();
        let id = value.as_string().expect("string");
        assert_eq!(env.vm.heap.strings.to_rust_string_lossy(id), "a");
    }

    #[test]
    fn annex_b_html_and_uri_edge_cases() {
        let mut env = TestEnv::new();
        env.cases(&[
            ("'x'.bold()", "<b>x</b>"),
            ("'x'.anchor('a\"b&c')", "<a name=\"a&quot;b&c\">x</a>"),
            ("encodeURIComponent('é') + unescape('%u0041')", "%C3%A9A"),
            ("escape('😀')", "%uD83D%uDE00"),
            ("decodeURIComponent('%E2%82%AC')", "€"),
        ]);
        for source in [
            "encodeURI(String.fromCharCode(0xD800))",
            "decodeURIComponent('%C0%AF')",
        ] {
            assert_eq!(err_kind(source), ErrorKind::UriError, "{source}");
        }
    }
}
