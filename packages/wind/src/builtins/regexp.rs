// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 RegExp constructor, prototype accessors, and String match helpers.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use super::number_ops::to_uint32;
use super::object::{define_data, set_function_meta};
use super::proxy::{construct_function, is_constructor_value};
use super::regexp_cache::{
    escape_regexp_pattern, escape_regexp_source, parse_regexp_flags_from_heap,
    regexp_flags_to_string, CompiledRegExp, RegExpCache, RegExpMatch,
};
use super::{
    FALSE, R, TRUE, alloc_proto, arg, err, fresh_object, make_array, make_array_owned, sval,
    to_bool, to_num, to_str, to_text, with_roots,
};
use crate::atom::Atom;
use crate::builtins::symbol::{
    SYMBOL_MATCH, SYMBOL_MATCH_ALL, SYMBOL_REPLACE, SYMBOL_SEARCH, SYMBOL_SPECIES, SYMBOL_SPLIT,
};
use crate::error::ErrorKind;
use crate::heap::{FLAG_CALLABLE, ObjectKind, ObjHeader, RegExpData, SlabClass};
use crate::host::HostHooks;
use crate::parser::RegExpFlags as Flags;
use crate::realm::Realm;
use crate::shape::{DictObject, PropertyFlags as PFlags};
use crate::value::{ObjectId as Oid, ShapeId, StringId as Sid, SymbolId, Value as V};
use crate::vm::{NativeFnPtr as NFn, Vm, get_element, get_property, set_element, set_property};

type H<'a> = &'a mut dyn HostHooks<Vm>;
const BAD: &str = "RegExp method called on incompatible receiver";
const MAX_LEN: u64 = 9_007_199_254_740_991;
const DOLLAR: u16 = b'$' as u16;
const ACCESSOR: PFlags = PFlags::CONFIGURABLE.union(PFlags::ACCESSOR);
const METHOD: PFlags = PFlags::WRITABLE.union(PFlags::CONFIGURABLE);
const STRINGS: u8 = 1;
const UNICODE: u8 = 2;
const V0: V = V::from_i32(0);
const V1: V = V::from_i32(1);
const V2: V = V::from_i32(2);
const V3: V = V::from_i32(3);
const V4: V = V::from_i32(4);
const FLAG_PROPS: [(&str, char); 8] = [
    ("hasIndices", 'd'),
    ("global", 'g'),
    ("ignoreCase", 'i'),
    ("multiline", 'm'),
    ("dotAll", 's'),
    ("unicode", 'u'),
    ("unicodeSets", 'v'),
    ("sticky", 'y'),
];

thread_local! {
    static CACHE: RefCell<RegExpCache> = RefCell::new(RegExpCache::new());
}

fn type_err(message: &str) -> crate::error::JsError {
    err(ErrorKind::TypeError, message)
}

#[rustfmt::skip]
fn prop(vm: &mut Vm, host: H<'_>, target: V, name: &str) -> R<V> { let atom = vm.atoms.intern(name); get_property(vm, host, target, atom) }
#[rustfmt::skip]
fn sym_prop(vm: &mut Vm, host: H<'_>, target: V, symbol: SymbolId) -> R<V> { get_property(vm, host, target, Atom::from_symbol(symbol)) }
#[rustfmt::skip]
fn sv(id: Sid) -> V { V::from_string(id) }
#[rustfmt::skip]
fn num(n: u32) -> V { V::from_number(f64::from(n)) }
#[rustfmt::skip]
fn vnum(n: u64) -> V { V::from_number(n as f64) }
#[rustfmt::skip]
fn clear_ctor(vm: &mut Vm, native: V) { if let Some(id) = native.as_object() { let mut header = vm.heap.header(id); header.flags &= !crate::heap::FLAG_CTOR; vm.heap.set_header(id, &header); } }
#[rustfmt::skip]
fn data_prop(vm: &mut Vm, target: V, name: &str, value: V) -> R<()> {
    let id = target.as_object().ok_or_else(|| type_err(BAD))?;
    let atom = vm.atoms.intern(name);
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array {
        let mut stripped = header; stripped.proto = None; vm.heap.set_header(id, &stripped);
        let mut dummy = crate::DefaultHost;
        let outcome = set_property(vm, &mut dummy, target, atom, value, false);
        let mut restored = vm.heap.header(id); restored.proto = header.proto; vm.heap.set_header(id, &restored);
        outcome?;
        return Ok(());
    }
    define_data(vm, id, atom, value, PFlags::DEFAULT)?;
    Ok(())
}
#[rustfmt::skip]
fn is_regexp(vm: &mut Vm, host: H<'_>, value: V) -> R<bool> {
    let Some(id) = value.as_object() else { return Ok(false); };
    let matcher = sym_prop(vm, host, value, SYMBOL_MATCH)?;
    if !matcher.is_undefined() { return Ok(to_bool(vm, matcher)); }
    Ok(vm.heap.kind_of(id) == ObjectKind::RegExp)
}
#[rustfmt::skip]
fn flags_string(vm: &mut Vm, host: H<'_>, this: V) -> R<String> {
    let value = prop(vm, host, this, "flags")?;
    let id = to_str(vm, value)?;
    Ok(vm.heap.strings.to_rust_string_lossy(id))
}
#[rustfmt::skip]
fn regexp_ctor_value(vm: &mut Vm) -> V { let atom = vm.atoms.intern("RegExp"); vm.global_binding(atom).map_or(V::UNDEFINED, |binding| binding.value) }
#[rustfmt::skip]
fn same_object(a: V, b: V) -> bool { matches!((a.as_object(), b.as_object()), (Some(left), Some(right)) if left == right) }
#[rustfmt::skip]
fn species_constructor(vm: &mut Vm, host: H<'_>, object: V) -> R<V> {
    let default = regexp_ctor_value(vm);
    let ctor = prop(vm, host, object, "constructor")?;
    if ctor.is_undefined() { return Ok(default); }
    if !ctor.is_object() { return Err(type_err("RegExp constructor is not an object")); }
    let species = sym_prop(vm, host, ctor, SYMBOL_SPECIES)?;
    if species.is_nullish() { return Ok(default); }
    if is_constructor_value(vm, species) { Ok(species) } else { Err(type_err("species is not a constructor")) }
}
#[rustfmt::skip]
fn advance_index(input: &[u16], index: u64, unicode: bool) -> u64 {
    let next = index.saturating_add(1);
    if !unicode || next >= input.len() as u64 { return next; }
    match (input.get(index as usize), input.get(next as usize)) {
        (Some(&first), Some(&second)) if (0xD800..=0xDBFF).contains(&first) && (0xDC00..=0xDFFF).contains(&second) => next + 1,
        _ => next,
    }
}

fn vb(flag: bool) -> V {
    if flag { TRUE } else { FALSE }
}

/// Installs the RegExp constructor, prototype accessors, and methods.
pub fn install_regexp_builtins(vm: &mut Vm, realm: &mut Realm) {
    let _ = realm;
    install_regexp_builtins_core(vm);
}

/// Installs RegExp builtins using the intrinsics carried by `vm`.
pub fn install_regexp_builtins_core(vm: &mut Vm) {
    let _ = with_roots(vm, install_into_vm);
}

#[rustfmt::skip]
fn install_into_vm(vm: &mut Vm) -> R<()> {
    let proto = match vm.intrinsics.regexp_proto { Some(p) => p, None => { let p = alloc_proto(vm, vm.intrinsics.object_proto); vm.intrinsics.regexp_proto = Some(p); p } };
    vm.root_temp(V::from_object(proto));
    ensure_dict(vm, proto);
    for (name, func) in [("source", regexp_source_get as NFn), ("flags", regexp_flags_get), ("global", regexp_global_get), ("ignoreCase", regexp_ignore_case_get), ("multiline", regexp_multiline_get), ("dotAll", regexp_dot_all_get), ("sticky", regexp_sticky_get), ("unicode", regexp_unicode_get), ("unicodeSets", regexp_unicode_sets_get), ("hasIndices", regexp_has_indices_get)] {
        add_getter(vm, proto, name, func);
    }
    for (name, func, length) in [("exec", regexp_exec as NFn, 1), ("test", regexp_test, 1), ("toString", regexp_to_string, 0)] { add_native(vm, proto, name, func, length, METHOD); }
    for (symbol, name, func, length) in [
        (SYMBOL_MATCH, "[Symbol.match]", regexp_match as NFn, 1),
        (SYMBOL_MATCH_ALL, "[Symbol.matchAll]", regexp_match_all, 1),
        (SYMBOL_REPLACE, "[Symbol.replace]", regexp_replace, 2),
        (SYMBOL_SEARCH, "[Symbol.search]", regexp_search, 1),
        (SYMBOL_SPLIT, "[Symbol.split]", regexp_split, 2),
    ] {
        add_symbol_native(vm, proto, symbol, name, func, length);
    }
    let atom = vm.atoms.intern("RegExp");
    let ctor = vm.register_native(atom, regexp_ctor);
    set_function_meta(vm, ctor, "RegExp", 2);
    vm.declare_global(atom, ctor, true);
    vm.root_temp(ctor);
    let ctor_id = ctor.as_object().unwrap_or(proto);
    ensure_dict(vm, ctor_id);
    dict_put(vm, ctor_id, "prototype", PFlags::NONE, V::from_object(proto));
    let atom = vm.atoms.intern("escape"); let escape = vm.register_native(atom, regexp_escape);
    set_function_meta(vm, escape, "escape", 1); clear_ctor(vm, escape);
    dict_put(vm, ctor_id, "escape", METHOD, escape);
    let species_name = vm.atoms.intern("get [Symbol.species]");
    let species = vm.register_native(species_name, regexp_species_get);
    set_function_meta(vm, species, "get [Symbol.species]", 0);
    clear_ctor(vm, species);
    dict_put_atom(vm, ctor_id, Atom::from_symbol(SYMBOL_SPECIES), ACCESSOR, species);
    dict_put(vm, proto, "constructor", METHOD, ctor);
    Ok(())
}

fn ensure_dict(vm: &mut Vm, id: Oid) {
    if vm.heap.header(id).shape == ShapeId::DICT {
        return;
    }
    let raw = vm.heap.alloc_dict(DictObject::new()).raw();
    let mut header = vm.heap.header(id);
    header.shape = ShapeId::DICT;
    header.aux = raw;
    vm.heap.set_header(id, &header);
}

fn dict_put(vm: &mut Vm, id: Oid, name: &str, flags: PFlags, value: V) {
    let atom = vm.atoms.intern(name);
    dict_put_atom(vm, id, atom, flags, value);
}

fn dict_put_atom(vm: &mut Vm, id: Oid, atom: Atom, flags: PFlags, value: V) {
    let raw = vm.heap.header(id).aux;
    if let Some(dict) = vm.heap.dicts.get_raw_mut(raw) {
        dict.insert(atom, flags, value, V::UNDEFINED);
    }
}

fn add_native(vm: &mut Vm, id: Oid, name: &str, func: NFn, length: u32, flags: PFlags) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    set_function_meta(vm, native, name, length);
    clear_ctor(vm, native);
    dict_put_atom(vm, id, atom, flags, native);
}

fn add_getter(vm: &mut Vm, id: Oid, name: &str, func: NFn) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    let display = format!("get {name}");
    set_function_meta(vm, native, &display, 0);
    clear_ctor(vm, native);
    dict_put_atom(vm, id, atom, ACCESSOR, native);
}

#[rustfmt::skip]
fn add_symbol_native(vm: &mut Vm, id: Oid, symbol: SymbolId, name: &str, func: NFn, length: u32) {
    let key = Atom::from_symbol(symbol);
    let name_atom = vm.atoms.intern(name);
    let native = vm.register_native(name_atom, func);
    clear_ctor(vm, native);
    set_function_meta(vm, native, name, length);
    dict_put_atom(vm, id, key, METHOD, native);
}

fn compiled_for(vm: &mut Vm, source: Sid, flags: Flags) -> R<Rc<CompiledRegExp>> {
    CACHE.with(|cell| cell.borrow_mut().compile_heap(&vm.heap, source, flags))
}

fn regexp_id(vm: &Vm, value: V) -> Option<Oid> {
    value
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::RegExp)
}

fn regexp_data(vm: &Vm, value: V) -> R<(Oid, RegExpData, Flags)> {
    let id = regexp_id(vm, value).ok_or_else(|| type_err(BAD))?;
    let raw = vm.heap.header(id).payload as u32;
    let data = vm
        .heap
        .regexps
        .get_raw(raw)
        .copied()
        .ok_or_else(|| type_err("invalid RegExp object"))?;
    let flags = parse_regexp_flags_from_heap(&vm.heap, data.flags)?;
    Ok((id, data, flags))
}

fn parse_flags(vm: &mut Vm, value: V) -> R<Flags> {
    let id = to_str(vm, value)?;
    parse_regexp_flags_from_heap(&vm.heap, id)
}

fn is_callable(vm: &Vm, value: V) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn)
        || (header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0)
}

fn last_index_atom(vm: &mut Vm) -> Atom {
    vm.atoms.intern("lastIndex")
}

fn get_last_index(vm: &mut Vm, host: H<'_>, rx: V) -> R<V> {
    let value = prop(vm, host, rx, "lastIndex")?;
    Ok(if value.is_undefined() && regexp_id(vm, rx).is_some() {
        V0
    } else {
        value
    })
}

fn set_last_index(vm: &mut Vm, host: H<'_>, rx: V, value: V) -> R<()> {
    let atom = last_index_atom(vm);
    set_property(vm, host, rx, atom, value, true)?;
    Ok(())
}

fn set_li(vm: &mut Vm, host: H<'_>, rx: V, value: u32) -> R<()> {
    set_last_index(vm, host, rx, num(value))
}

fn result_zero(vm: &mut Vm, host: H<'_>, result: V) -> R<Sid> {
    let value = get_element(vm, host, result, V0)?;
    to_str(vm, value)
}

fn fresh(vm: &mut Vm, proto: Option<Oid>, class: SlabClass) -> V {
    let id = fresh_object(vm, ObjectKind::Ordinary, class, ShapeId::EMPTY, proto);
    V::from_object(id)
}

fn fresh_obj(vm: &mut Vm) -> V {
    let proto = vm.intrinsics.object_proto;
    fresh(vm, proto, SlabClass::Class2)
}

fn fresh_null(vm: &mut Vm) -> V {
    fresh(vm, None, SlabClass::Class3)
}

fn alloc_regexp(vm: &mut Vm, src: Sid, ftext: Sid, bits: Flags) -> R<V> {
    with_roots(vm, |vm| {
        vm.root_temp(sv(src));
        vm.root_temp(sv(ftext));
        let raw = vm.heap.regexps.alloc_raw(RegExpData {
            source: src,
            flags: ftext,
            flags_bits: u32::from(bits.0),
        });
        let mut dict = DictObject::new();
        let atom = last_index_atom(vm);
        dict.insert(atom, PFlags::WRITABLE, V0, V::UNDEFINED);
        let aux = vm.heap.alloc_dict(dict).raw();
        let header = ObjHeader {
            proto: vm.intrinsics.regexp_proto,
            shape: ShapeId::DICT,
            aux,
            payload: u64::from(raw),
            ..ObjHeader::new(ObjectKind::RegExp)
        };
        Ok(V::from_object(
            vm.rooted_alloc_object(SlabClass::Class1, header),
        ))
    })
}

#[rustfmt::skip]
fn regexp_ctor(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    let (pattern, flags_arg) = (arg(args, 0), arg(args, 1));
    let constructing = this.as_object().filter(|&id| vm.heap.kind_of(id) == ObjectKind::NativeFn)
        .and_then(|id| vm.natives.get(vm.heap.header(id).aux_u32 as usize).copied())
        .is_some_and(|native| native.name == vm.atoms.intern("RegExp"));
    let pattern_is_regexp = is_regexp(vm, host, pattern)?;
    if !constructing && pattern_is_regexp && flags_arg.is_undefined() {
        let ctor = prop(vm, host, pattern, "constructor")?;
        if same_object(ctor, regexp_ctor_value(vm)) { return Ok(pattern); }
    }
    let (source, bits) = match regexp_id(vm, pattern) {
        Some(id) => {
            let (_, data, flags) = regexp_data(vm, V::from_object(id))?;
            (data.source, if flags_arg.is_undefined() { flags } else { parse_flags(vm, flags_arg)? })
        }
        None if pattern_is_regexp => {
            let src = prop(vm, host, pattern, "source")?;
            let source = to_str(vm, src)?;
            let flags = if flags_arg.is_undefined() { prop(vm, host, pattern, "flags")? } else { flags_arg };
            (source, parse_flags(vm, flags)?)
        }
        None => {
            let source = if pattern.is_undefined() { Sid::EMPTY } else { to_str(vm, pattern)? };
            (source, if flags_arg.is_undefined() { Flags(0) } else { parse_flags(vm, flags_arg)? })
        }
    };
    let _ = compiled_for(vm, source, bits)?;
    let canonical = regexp_flags_to_string(bits);
    let canonical_id = vm.heap.strings.intern_latin1(canonical.as_bytes());
    alloc_regexp(vm, source, canonical_id, bits)
}

#[rustfmt::skip]
fn regexp_species_get(_: &mut Vm, _: H<'_>, this: V, _: &[V]) -> R<V> { Ok(this) }

fn receiver_flags(vm: &Vm, this: V) -> R<Option<Flags>> {
    let id = this.as_object().ok_or_else(|| type_err(BAD))?;
    if vm.heap.kind_of(id) == ObjectKind::RegExp {
        return Ok(Some(regexp_data(vm, this)?.2));
    }
    if Some(id) == vm.intrinsics.regexp_proto {
        return Ok(None);
    }
    Err(type_err(BAD))
}

macro_rules! flag_getter {
    ($name:ident, $bit:expr) => {
        fn $name(vm: &mut Vm, _: H<'_>, this: V, _: &[V]) -> R<V> {
            match receiver_flags(vm, this)? {
                Some(flags) if flags.0 & $bit != 0 => Ok(TRUE),
                Some(_) => Ok(FALSE),
                None => Ok(V::UNDEFINED),
            }
        }
    };
}

flag_getter!(regexp_global_get, Flags::GLOBAL);
flag_getter!(regexp_ignore_case_get, Flags::IGNORE_CASE);
flag_getter!(regexp_multiline_get, Flags::MULTILINE);
flag_getter!(regexp_dot_all_get, Flags::DOT_ALL);
flag_getter!(regexp_sticky_get, Flags::STICKY);
flag_getter!(regexp_unicode_get, Flags::UNICODE);
flag_getter!(regexp_unicode_sets_get, Flags::UNICODE_SETS);
flag_getter!(regexp_has_indices_get, Flags::HAS_INDICES);

#[rustfmt::skip]
fn regexp_source_get(vm: &mut Vm, _: H<'_>, this: V, _: &[V]) -> R<V> {
    let id = this.as_object().ok_or_else(|| type_err(BAD))?;
    if vm.heap.kind_of(id) == ObjectKind::RegExp { let source = regexp_data(vm, this)?.1.source; return Ok(sv(escape_regexp_source(&mut vm.heap, source))); }
    if Some(id) == vm.intrinsics.regexp_proto { return Ok(sval(vm, "(?:)")); }
    Err(type_err(BAD))
}

#[rustfmt::skip]
fn regexp_flags_get(vm: &mut Vm, host: H<'_>, this: V, _: &[V]) -> R<V> {
    this.as_object().ok_or_else(|| type_err("RegExp flags getter called on non-object"))?;
    let mut text = String::new();
    for (name, flag) in FLAG_PROPS { let value = prop(vm, host, this, name)?; if to_bool(vm, value) { text.push(flag); } }
    Ok(sval(vm, &text))
}

#[rustfmt::skip]
pub fn regexp_split(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    this.as_object().ok_or_else(|| type_err("RegExp split called on non-object"))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let input = to_str(vm, arg(args, 0))?; let input_value = sv(input); vm.root_temp(input_value);
        let ctor = species_constructor(vm, host, this)?; vm.root_temp(ctor);
        let flags = flags_string(vm, host, this)?;
        let new_flags = if flags.contains('y') { flags.clone() } else { format!("{flags}y") };
        let flags_value = sval(vm, &new_flags); vm.root_temp(flags_value);
        let splitter = construct_function(vm, host, ctor, &[this, flags_value], ctor)?; vm.root_temp(splitter);
        let limit_arg = arg(args, 1);
        let limit = if limit_arg.is_undefined() { u64::from(u32::MAX) } else { u64::from(to_uint32(to_num(vm, limit_arg)?)) };
        if limit == 0 { return make_array(vm, &[]); }
        let unicode = flags.contains('u') || flags.contains('v');
        let units = vm.heap.strings.code_units(input); let size = units.len();
        if size == 0 { let probe = exec_abstract(vm, host, splitter, input)?; return if probe.is_nullish() { make_array(vm, &[input_value]) } else { make_array(vm, &[]) }; }
        let size32 = size as u32;
        let (mut parts, mut p, mut q): (Vec<V>, u32, u32) = (Vec::new(), 0, 0);
        while q < size32 {
            set_last_index(vm, host, splitter, num(q))?;
            let z = exec_abstract(vm, host, splitter, input)?; vm.root_temp(z);
            if z.is_nullish() { q = clamp_u32(advance_index(&units, u64::from(q), unicode)); continue; }
            let last = prop(vm, host, splitter, "lastIndex")?;
            let e = clamp_u32(to_length(vm, last)?).min(size32);
            if e == p { q = clamp_u32(advance_index(&units, u64::from(q), unicode)); continue; }
            let head = slice_value(vm, input, &(p..q)); vm.root_temp(head); parts.push(head);
            if parts.len() as u64 >= limit { return make_array_owned(vm, parts); }
            p = e;
            let length_value = prop(vm, host, z, "length")?;
            let captures = to_length(vm, length_value)?.saturating_sub(1);
            let mut index = 1u64;
            while index <= captures {
                let capture = get_element(vm, host, z, V::from_number(index as f64))?;
                vm.root_temp(capture); parts.push(capture);
                if parts.len() as u64 >= limit { return make_array_owned(vm, parts); }
                index += 1;
            }
            q = p;
        }
        let tail = slice_value(vm, input, &(p..size32)); vm.root_temp(tail); parts.push(tail);
        make_array_owned(vm, parts)
    })
}

#[rustfmt::skip]
fn regexp_to_string(vm: &mut Vm, host: H<'_>, this: V, _: &[V]) -> R<V> {
    this.as_object().ok_or_else(|| type_err("RegExp toString called on non-object"))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let source = prop(vm, host, this, "source")?; vm.root_temp(source);
        let flags = prop(vm, host, this, "flags")?; vm.root_temp(flags);
        let (source, flags) = (to_text(vm, source)?, to_text(vm, flags)?);
        Ok(sval(vm, &format!("/{source}/{flags}")))
    })
}

#[rustfmt::skip]
fn to_length(vm: &mut Vm, value: V) -> R<u64> {
    let number = to_num(vm, value)?;
    if number.is_nan() || number <= 0.0 { return Ok(0); }
    if number == f64::INFINITY { return Ok(MAX_LEN); }
    Ok((number.trunc() as u64).min(MAX_LEN))
}

#[rustfmt::skip]
fn clamp_u32(value: u64) -> u32 { u32::try_from(value).unwrap_or(u32::MAX) }

#[rustfmt::skip]
fn slice_value(vm: &mut Vm, input: Sid, range: &Range<u32>) -> V { let len = range.end.saturating_sub(range.start); sv(vm.heap.strings.slice(input, range.start, len)) }

#[rustfmt::skip]
fn builtin_exec(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<V> {
    let (_, data, flags) = regexp_data(vm, rx)?;
    let (global, sticky) = (flags.0 & Flags::GLOBAL != 0, flags.0 & Flags::STICKY != 0);
    let tracked = global || sticky;
    with_roots(vm, |vm| {
        vm.root_temp(rx);
        vm.root_temp(sv(input));
        let last = get_last_index(vm, host, rx)?;
        vm.root_temp(last);
        let start = to_length(vm, last)?;
        if tracked && start > u64::from(vm.heap.strings.len(input)) { set_li(vm, host, rx, 0)?; return Ok(V::NULL); }
        let search = if tracked { start } else { 0 };
        let compiled = compiled_for(vm, data.source, flags)?;
        let Some(matched) = compiled.exec_heap(&mut vm.heap, input, clamp_u32(search)) else {
            if tracked { set_li(vm, host, rx, 0)?; }
            return Ok(V::NULL);
        };
        if tracked { set_last_index(vm, host, rx, num(matched.range.end))?; }
        build_match_array(vm, host, input, &matched)
    })
}

fn regexp_exec(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    regexp_data(vm, this)?;
    let input = to_str(vm, arg(args, 0))?;
    builtin_exec(vm, host, this, input)
}

#[rustfmt::skip]
fn exec_abstract(vm: &mut Vm, host: H<'_>, rx: V, input: Sid) -> R<V> {
    let rx_id = rx.as_object().ok_or_else(|| type_err(BAD))?;
    with_roots(vm, |vm| {
        vm.root_temp(rx);
        let exec = prop(vm, host, rx, "exec")?; vm.root_temp(exec);
        if is_callable(vm, exec) {
            let result = vm.call_value(exec, rx, &[sv(input)], host)?;
            if !result.is_object() && !result.is_null() { return Err(type_err("RegExp exec result must be an object or null")); }
            return Ok(result);
        }
        if vm.heap.kind_of(rx_id) == ObjectKind::RegExp { return builtin_exec(vm, host, rx, input); }
        Err(type_err(BAD))
    })
}

#[rustfmt::skip]
fn regexp_test(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    this.as_object().ok_or_else(|| type_err("RegExp test called on non-RegExp"))?;
    let input = to_str(vm, arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(this); vm.root_temp(sv(input));
        let result = exec_abstract(vm, host, this, input)?;
        Ok(if result.is_nullish() { FALSE } else { TRUE })
    })
}

#[rustfmt::skip]
fn build_match_array(vm: &mut Vm, _host: H<'_>, input: Sid, matched: &RegExpMatch) -> R<V> {
    with_roots(vm, |vm| {
        let input_value = sv(input); vm.root_temp(input_value);
        let mut elements = Vec::with_capacity(1 + matched.captures.len());
        let whole = slice_value(vm, input, &matched.range); vm.root_temp(whole); elements.push(whole);
        for capture in &matched.captures {
            let value = capture.as_ref().map_or(V::UNDEFINED, |range| slice_value(vm, input, range));
            vm.root_temp(value); elements.push(value);
        }
        let result = make_array_owned(vm, elements)?; vm.root_temp(result);
        data_prop(vm, result, "index", num(matched.range.start))?;
        data_prop(vm, result, "input", input_value)?;
        let groups = if matched.named_groups.is_empty() { V::UNDEFINED } else { named_obj(vm, input, matched, false)? };
        vm.root_temp(groups); data_prop(vm, result, "groups", groups)?;
        if matched.indices.is_some() { let indices = build_indices(vm, input, matched)?; vm.root_temp(indices); data_prop(vm, result, "indices", indices)?; }
        Ok(result)
    })
}

#[rustfmt::skip]
fn named_obj(vm: &mut Vm, i: Sid, m: &RegExpMatch, ind: bool) -> R<V> {
    with_roots(vm, |vm| {
        let value = fresh_null(vm); vm.root_temp(value);
        let mut seen: Vec<&str> = Vec::new();
        for (name, _) in m.named_groups.iter() {
            if seen.iter().any(|&previous| previous == name.as_ref()) { continue; }
            seen.push(name.as_ref());
            let group = match m.named_group_range(name) { Some(r) if ind => build_pair(vm, &r)?, Some(r) => slice_value(vm, i, &r), None => V::UNDEFINED };
            vm.root_temp(group);
            data_prop(vm, value, name, group)?;
        }
        Ok(value)
    })
}

#[rustfmt::skip]
fn build_pair(vm: &mut Vm, range: &Range<u32>) -> R<V> { make_array(vm, &[num(range.start), num(range.end)]) }

#[rustfmt::skip]
fn build_indices(vm: &mut Vm, input: Sid, matched: &RegExpMatch) -> R<V> {
    let spans = matched.indices.as_deref().unwrap_or(&[]);
    with_roots(vm, |vm| {
        let mut elements = Vec::with_capacity(spans.len());
        for span in spans {
            let value = match span { Some(range) => build_pair(vm, range)?, None => V::UNDEFINED };
            vm.root_temp(value); elements.push(value);
        }
        let result = make_array_owned(vm, elements)?; vm.root_temp(result);
        let groups = if matched.named_groups.is_empty() { V::UNDEFINED } else { named_obj(vm, input, matched, true)? };
        vm.root_temp(groups); data_prop(vm, result, "groups", groups)?;
        Ok(result)
    })
}

#[rustfmt::skip]
fn collect_all(vm: &mut Vm, host: H<'_>, rx: V, input: Sid, opts: u8) -> R<Vec<V>> {
    set_li(vm, host, rx, 0)?;
    let units = vm.heap.strings.code_units(input);
    let unicode = opts & UNICODE != 0;
    let mut results = Vec::new();
    loop {
        let result = exec_abstract(vm, host, rx, input)?; vm.root_temp(result);
        if result.is_nullish() { return Ok(results); }
        let match_id = result_zero(vm, host, result)?;
        if vm.heap.strings.len(match_id) == 0 {
            let last = get_last_index(vm, host, rx)?;
            let next = advance_index(&units, to_length(vm, last)?, unicode);
            set_last_index(vm, host, rx, vnum(next))?;
        }
        let value = if opts & STRINGS != 0 { sv(match_id) } else { result };
        vm.root_temp(value); results.push(value);
    }
}

/// Implements `RegExp.prototype[Symbol.match]`.
#[rustfmt::skip]
pub fn regexp_match(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    this.as_object().ok_or_else(|| type_err("RegExp match called on non-object"))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let input = to_str(vm, arg(args, 0))?; vm.root_temp(sv(input));
        let flags = flags_string(vm, host, this)?;
        if !flags.contains('g') { return exec_abstract(vm, host, this, input); }
        let unicode = flags.contains('u') || flags.contains('v');
        let matches = collect_all(vm, host, this, input, STRINGS | if unicode { UNICODE } else { 0 })?;
        if matches.is_empty() { return Ok(V::NULL); }
        make_array_owned(vm, matches)
    })
}

/// Implements `RegExp.prototype[Symbol.matchAll]`.
#[rustfmt::skip]
pub fn regexp_match_all(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    this.as_object().ok_or_else(|| type_err("RegExp matchAll called on non-object"))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let input = to_str(vm, arg(args, 0))?; let input_value = sv(input); vm.root_temp(input_value);
        let ctor = species_constructor(vm, host, this)?; vm.root_temp(ctor);
        let flags = flags_string(vm, host, this)?;
        let flags_value = sval(vm, &flags); vm.root_temp(flags_value);
        let matcher = construct_function(vm, host, ctor, &[this, flags_value], ctor)?; vm.root_temp(matcher);
        let last = prop(vm, host, this, "lastIndex")?; vm.root_temp(last);
        let last_len = to_length(vm, last)?;
        set_last_index(vm, host, matcher, vnum(last_len))?;
        let unicode = flags.contains('u') || flags.contains('v');
        let global = flags.contains('g');
        let state = make_array(vm, &[matcher, input_value, vb(unicode), vb(global), FALSE])?; vm.root_temp(state);
        let iterator = fresh_obj(vm); vm.root_temp(iterator);
        let id = iterator.as_object().expect("object");
        ensure_dict(vm, id);
        dict_put(vm, id, "state", PFlags::NONE, state);
        add_native(vm, id, "next", regexp_match_all_next, 0, METHOD);
        Ok(iterator)
    })
}

#[rustfmt::skip]
fn regexp_match_all_next(vm: &mut Vm, host: H<'_>, this: V, _: &[V]) -> R<V> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let state = prop(vm, host, this, "state")?; vm.root_temp(state);
        let done = get_element(vm, host, state, V4)?;
        if to_bool(vm, done) { return make_iter_result(vm, host, V::UNDEFINED, true); }
        let rx = get_element(vm, host, state, V0)?; vm.root_temp(rx);
        let input = get_element(vm, host, state, V1)?; vm.root_temp(input);
        let input_id = input.as_string().ok_or_else(|| type_err("invalid matchAll iterator"))?;
        let result = exec_abstract(vm, host, rx, input_id)?; vm.root_temp(result);
        if result.is_nullish() {
            set_element(vm, host, state, V4, TRUE, false)?;
            return make_iter_result(vm, host, V::UNDEFINED, true);
        }
        let flag = get_element(vm, host, state, V3)?; let global = to_bool(vm, flag);
        if !global { set_element(vm, host, state, V4, TRUE, false)?; }
        let match_id = result_zero(vm, host, result)?;
        if global && vm.heap.strings.len(match_id) == 0 {
            let flag = get_element(vm, host, state, V2)?; let unicode = to_bool(vm, flag);
            let last = get_last_index(vm, host, rx)?;
            let units = vm.heap.strings.code_units(input_id);
            let next = advance_index(&units, to_length(vm, last)?, unicode);
            set_last_index(vm, host, rx, vnum(next))?;
        }
        make_iter_result(vm, host, result, false)
    })
}

#[rustfmt::skip]
fn make_iter_result(vm: &mut Vm, _host: H<'_>, value: V, done: bool) -> R<V> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let result = fresh_obj(vm); vm.root_temp(result);
        data_prop(vm, result, "value", value)?;
        data_prop(vm, result, "done", vb(done))?;
        Ok(result)
    })
}

/// Implements `RegExp.prototype[Symbol.search]`.
#[rustfmt::skip]
pub fn regexp_search(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    this.as_object().ok_or_else(|| type_err("RegExp search called on non-object"))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let input = to_str(vm, arg(args, 0))?; vm.root_temp(sv(input));
        let previous = get_last_index(vm, host, this)?; vm.root_temp(previous);
        if !same_value_number(previous, V0) { set_last_index(vm, host, this, V0)?; }
        let result = exec_abstract(vm, host, this, input)?; vm.root_temp(result);
        let current = get_last_index(vm, host, this)?;
        if !same_value_number(current, previous) { set_last_index(vm, host, this, previous)?; }
        if result.is_nullish() { return Ok(V::from_i32(-1)); }
        prop(vm, host, result, "index")
    })
}

#[rustfmt::skip]
fn same_value_number(a: V, b: V) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x == y && x.is_sign_negative() == y.is_sign_negative()) || (x.is_nan() && y.is_nan()),
        _ => a.to_bits() == b.to_bits(),
    }
}

struct Substitution<'a> {
    matched: &'a [u16],
    input: &'a [u16],
    position: usize,
    captures: &'a [Option<Vec<u16>>],
    named: Option<V>,
    template: &'a [u16],
}

#[rustfmt::skip]
fn subst_named(vm: &mut Vm, h: H<'_>, sub: &Substitution<'_>, at: usize, out: &mut Vec<u16>) -> R<usize> {
    let Some(named) = sub.named else { out.push(DOLLAR); return Ok(at + 1); };
    let body = at + 2;
    let Some(rel) = sub.template[body..].iter().position(|&u| u == u16::from(b'>')) else { out.push(DOLLAR); return Ok(at + 1); };
    let name = String::from_utf16_lossy(&sub.template[body..body + rel]);
    let value = prop(vm, h, named, &name)?;
    if !value.is_undefined() {
        let id = to_str(vm, value)?;
        out.extend_from_slice(&vm.heap.strings.code_units(id));
    }
    Ok(body + rel + 1)
}

#[rustfmt::skip]
fn append_numbered(t: &[u16], at: usize, caps: &[Option<Vec<u16>>], out: &mut Vec<u16>) -> usize {
    let digit = |unit: u16| usize::from(unit - u16::from(b'0'));
    let first = digit(t[at + 1]);
    let second = t.get(at + 2).copied().filter(|u| (0x30..=0x39).contains(u));
    for (candidate, step) in [(second.map_or(0, |u| first * 10 + digit(u)), 3), (first, 2)] {
        if (1..=caps.len()).contains(&candidate) {
            if let Some(units) = &caps[candidate - 1] { out.extend_from_slice(units); }
            return at + step;
        }
    }
    out.push(DOLLAR);
    at + 1
}

#[rustfmt::skip]
fn get_substitution(vm: &mut Vm, host: H<'_>, sub: &Substitution<'_>) -> R<Vec<u16>> {
    let mut out = Vec::with_capacity(sub.template.len());
    let mut i = 0usize;
    while i < sub.template.len() {
        let unit = sub.template[i];
        let Some(&next) = sub.template.get(i + 1) else { out.push(unit); break; };
        if unit != DOLLAR { out.push(unit); i += 1; continue; }
        i = match next {
            0x24 => { out.push(DOLLAR); i + 2 }
            0x26 => { out.extend_from_slice(sub.matched); i + 2 }
            0x60 => { out.extend_from_slice(&sub.input[..sub.position.min(sub.input.len())]); i + 2 }
            0x27 => { let end = sub.position.saturating_add(sub.matched.len()).min(sub.input.len()); out.extend_from_slice(&sub.input[end..]); i + 2 }
            0x3C => subst_named(vm, host, sub, i, &mut out)?,
            u if (u as u8).is_ascii_digit() => append_numbered(sub.template, i, sub.captures, &mut out),
            _ => { out.push(DOLLAR); i + 1 }
        };
    }
    Ok(out)
}

#[rustfmt::skip]
fn collect_captures(vm: &mut Vm, host: H<'_>, result: V) -> R<Vec<V>> {
    let length = prop(vm, host, result, "length")?;
    let count = usize::try_from(to_length(vm, length)?).unwrap_or(usize::MAX).saturating_sub(1);
    let mut captures = Vec::with_capacity(count.min(16));
    for index in 1..=count {
        let value = get_element(vm, host, result, V::from_number(index as f64))?;
        let capture = if value.is_undefined() { V::UNDEFINED } else { sv(to_str(vm, value)?) };
        vm.root_temp(capture);
        captures.push(capture);
    }
    Ok(captures)
}

struct ReplaceJob {
    input_id: Sid,
    input_units: Vec<u16>,
    template: Vec<u16>,
    function: Option<V>,
    output: Vec<u16>,
    next_source: usize,
}

#[rustfmt::skip]
fn repl_units(vm: &mut Vm, h: H<'_>, job: &ReplaceJob, at: (Sid, usize), caps: &[V], named: V) -> R<Vec<u16>> {
    let (matched, pos) = at;
    if let Some(function) = job.function {
        let matched = sv(matched);
        vm.root_temp(matched);
        let mut args = Vec::with_capacity(caps.len() + 4);
        args.push(matched);
        args.extend_from_slice(caps);
        args.push(V::from_number(pos as f64));
        let input = sv(job.input_id);
        vm.root_temp(input);
        args.push(input);
        if !named.is_undefined() { args.push(named); }
        let replaced = vm.call_value(function, V::UNDEFINED, &args, h)?;
        vm.root_temp(replaced);
        let id = to_str(vm, replaced)?;
        return Ok(vm.heap.strings.code_units(id));
    }
    if named.is_null() { return Err(type_err("named capture groups must be an object")); }
    let matched = vm.heap.strings.code_units(matched);
    let captures: Vec<Option<Vec<u16>>> = caps.iter().map(|v| v.as_string().map(|id| vm.heap.strings.code_units(id))).collect();
    let sub = Substitution { matched: &matched, input: &job.input_units, position: pos, captures: &captures, named: (!named.is_undefined()).then_some(named), template: &job.template };
    get_substitution(vm, h, &sub)
}

#[rustfmt::skip]
fn process_replace_result(vm: &mut Vm, host: H<'_>, result: V, job: &mut ReplaceJob) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(result);
        let matched = result_zero(vm, host, result)?;
        let match_len = vm.heap.strings.len(matched) as usize;
        let index = prop(vm, host, result, "index")?;
        let number = to_num(vm, index)?;
        let len = job.input_units.len();
        let pos = if number.is_nan() || number <= 0.0 { 0 } else if number >= len as f64 { len } else { number.trunc() as usize };
        let captures = collect_captures(vm, host, result)?;
        let named = prop(vm, host, result, "groups")?;
        vm.root_temp(named);
        let units = repl_units(vm, host, job, (matched, pos), &captures, named)?;
        if pos >= job.next_source {
            if let Some(head) = job.input_units.get(job.next_source..pos) { job.output.extend_from_slice(head); }
            job.output.extend_from_slice(&units);
            job.next_source = pos.saturating_add(match_len);
        }
        Ok(())
    })
}

/// Implements `RegExp.prototype[Symbol.replace]`.
#[rustfmt::skip]
pub fn regexp_replace(vm: &mut Vm, host: H<'_>, this: V, args: &[V]) -> R<V> {
    this.as_object().ok_or_else(|| type_err("RegExp replace called on non-object"))?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let input = to_str(vm, arg(args, 0))?;
        vm.root_temp(sv(input));
        let replace_value = arg(args, 1);
        vm.root_temp(replace_value);
        let function = is_callable(vm, replace_value).then_some(replace_value);
        let template = if function.is_some() { Vec::new() } else {
            let id = to_str(vm, replace_value)?;
            vm.root_temp(sv(id));
            vm.heap.strings.code_units(id)
        };
        let flags = flags_string(vm, host, this)?;
        let unicode = flags.contains('u') || flags.contains('v');
        let global = flags.contains('g');
        let results = if global { collect_all(vm, host, this, input, if unicode { UNICODE } else { 0 })? } else {
            let result = exec_abstract(vm, host, this, input)?;
            if result.is_nullish() { Vec::new() } else { vec![result] }
        };
        let mut job = ReplaceJob { input_id: input, input_units: vm.heap.strings.code_units(input), template, function, output: Vec::new(), next_source: 0 };
        for result in results { process_replace_result(vm, host, result, &mut job)?; }
        if let Some(tail) = job.input_units.get(job.next_source..) { job.output.extend_from_slice(tail); }
        Ok(sv(vm.heap.strings.intern_utf16(&job.output)))
    })
}

/// Implements `RegExp.escape`.
#[rustfmt::skip]
pub fn regexp_escape(vm: &mut Vm, _: H<'_>, _: V, args: &[V]) -> R<V> {
    let input = arg(args, 0).as_string().ok_or_else(|| type_err("escape needs string"))?;
    Ok(sv(escape_regexp_pattern(&mut vm.heap, input)))
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::DefaultHost;
    fn check(src: &str, expected: &str) { assert_eq!(crate::eval_fresh(src).expect(src), expected); }
    fn eval(r: &mut Realm, src: &str) -> V { let mut host = DefaultHost; r.eval_value(src, &mut host).expect(src) }
    fn text(vm: &Vm, value: V) -> String { vm.heap.strings.to_rust_string_lossy(value.as_string().expect("string")) }
    fn item(vm: &Vm, value: V, index: u32) -> V { let id = value.as_object().expect("array"); vm.heap.elements.get_elem(vm.heap.elements_of(id).expect("elements"), index).expect("item") }
    fn parts(vm: &Vm, value: V) -> String { let id = value.as_object().expect("array"); let len = vm.heap.elements.len(vm.heap.elements_of(id).expect("elements")); (0..len).map(|i| text(vm, item(vm, value, i))).collect::<Vec<_>>().join("|") }
    #[test]
    fn exec_test_and_last_index() {
        check("var s='a1 b22';var r=/([a-z])(\\d+)/g;var m1=r.exec(s);var a1=r.lastIndex;var m2=r.exec(s);var a2=r.lastIndex;var miss=r.exec(s);var a3=r.lastIndex;[m1[0],m1[1],m1[2],m1.index,m1.input,a1,m2[0],a2,miss===null,a3].join('|')", "a1|a|1|0|a1 b22|2|b22|6|true|0");
        check("var y=/a/y;y.lastIndex=1;var hit=y.exec('ba');var after=y.lastIndex;var fail=y.exec('ba');var t=/b/g;var first=t.test('abc');var l1=t.lastIndex;var second=t.test('abc');var l2=t.lastIndex;[hit[0],hit.index,after,fail===null,y.lastIndex,first,l1,second,l2].join('|')", "a|1|2|true|0|true|2|false|0");
    }
    #[test]
    fn named_groups_indices_and_accessors() {
        check("var m=/(?<year>\\d{4})-(?<month>\\d{2})/.exec('on 2026-12!');var d=/(?<x>a)(b)?/d.exec('a');var idx=d.indices;[m[0],m[1],m[2],m.groups.year,m.groups.month,m.groups.missing===undefined,m.index,m.input,idx[0][0],idx[0][1],idx[1][0],idx[1][1],idx[2]===undefined,idx.groups.x[0],idx.groups.x[1],idx.groups.y===undefined].join('|')", "2026-12|2026|12|2026|12|true|3|on 2026-12!|0|1|0|1|true|0|1|true");
        let mut r = Realm::new().expect("realm");
        let groups = eval(&mut r, "var g=/(?<x>a)/.exec('a').groups;g");
        assert_eq!(r.vm.heap.header(groups.as_object().expect("groups")).proto, None);
        check("var r=new RegExp('a/b','dgimsuy');[r.source,r.flags,r.global,r.ignoreCase,r.multiline,r.dotAll,r.sticky,r.unicode,r.unicodeSets,r.hasIndices,r.lastIndex,RegExp.prototype.source,RegExp.prototype.flags,RegExp.prototype.global===undefined,RegExp.prototype.toString.call(RegExp.prototype)].join('|')", "a\\/b|dgimsuy|true|true|true|true|true|true|false|true|0|(?:)||true|/(?:)/");
    }
    #[test]
    fn constructor_escape_and_to_string() {
        check("var r=/a/g;[RegExp(r)===r&&new RegExp(r)!==r&&new RegExp(r).flags==='g'&&RegExp(r,'i').flags==='i'&&new RegExp(/a/g,undefined).flags==='g'&&new RegExp('a','g').toString()==='/a/g'&&new RegExp('a','g').lastIndex===0,RegExp.escape('a-b.c'),RegExp.escape('The Quick Brown Fox'),RegExp.escape(' \\t\\n'),RegExp.escape('é😀_')].join('|')", "true|\\x61\\x2db\\.c|\\x54he\\x20Quick\\x20Brown\\x20Fox|\\x20\\t\\n|é😀_");
        check("var threw=false;try{RegExp.escape(1);}catch(e){threw=(e instanceof TypeError)&&e.message==='escape needs string';}var bad=false;try{new RegExp('(');}catch(e){bad=(e instanceof SyntaxError)&&e.message.length>0;}threw&&bad", "true");
    }
    #[test]
    fn symbol_helpers_and_match_all() {
        let mut r = Realm::new().expect("realm");
        let mut host = DefaultHost;
        let rx = eval(&mut r, "var r=/a(b)?/g;r"); let input = eval(&mut r, "var s='ab a';s"); let pairs = eval(&mut r, "var pairs='a1 b22';pairs");
        let matched = regexp_match(&mut r.vm, &mut host, rx, &[input]).expect("match");
        assert_eq!(text(&r.vm, item(&r.vm, matched, 0)), "ab"); assert_eq!(text(&r.vm, item(&r.vm, matched, 1)), "a");
        assert_eq!(regexp_search(&mut r.vm, &mut host, rx, &[input]).expect("search").as_i32(), Some(0));
        let plain = eval(&mut r, "var p=/z/;p");
        assert_eq!(regexp_search(&mut r.vm, &mut host, plain, &[input]).expect("search").as_i32(), Some(-1));
        let splitter = eval(&mut r, "var sp=/(b)?/;sp"); let split_input = eval(&mut r, "var t='abc';t");
        let out = regexp_split(&mut r.vm, &mut host, splitter, &[split_input]).expect("split"); assert_eq!(parts(&r.vm, out), "a|b|c");
        let sep = eval(&mut r, "var sep=/\\s*,\\s*/;sep"); let csv = eval(&mut r, "var csv=' a, b ,c';csv");
        let out = regexp_split(&mut r.vm, &mut host, sep, &[csv]).expect("split"); assert_eq!(parts(&r.vm, out), " a|b|c");
        let template = eval(&mut r, "var rep='<$2:$1:$&:$$>';rep");
        let out = regexp_replace(&mut r.vm, &mut host, rx, &[input, template]).expect("replace"); assert_eq!(text(&r.vm, out), "<$2:b:ab:$> <$2::a:$>");
        let digit_rx = eval(&mut r, "var dr=/(\\w)(\\d+)/g;dr"); let replacement = eval(&mut r, "var nr='<$2-$1-$&>';nr");
        let out = regexp_replace(&mut r.vm, &mut host, digit_rx, &[pairs, replacement]).expect("replace"); assert_eq!(text(&r.vm, out), "<1-a-a1> <22-b-b22>");
        let named_rx = eval(&mut r, "var nn=/(?<w>[a-z])(?<n>\\d+)/g;nn"); let named_template = eval(&mut r, "var nt='$<n>-$<w>-$<missing>';nt");
        let out = regexp_replace(&mut r.vm, &mut host, named_rx, &[pairs, named_template]).expect("replace"); assert_eq!(text(&r.vm, out), "1-a- 22-b-");
        let func_rx = eval(&mut r, "var fr=/(\\w+)-(\\w+)/g;fr"); let dash_input = eval(&mut r, "var ds='a-b c-d';ds");
        let func = eval(&mut r, "var f=function(w,x,y,o,s){return y+':'+x+':'+o+':'+s.length;};f");
        let out = regexp_replace(&mut r.vm, &mut host, func_rx, &[dash_input, func]).expect("replace"); assert_eq!(text(&r.vm, out), "b:a:0:7 d:c:4:7");
        let empty_rx = eval(&mut r, "var er=/(?:)/g;er"); let ab = eval(&mut r, "var ab='ab';ab"); let dash = eval(&mut r, "var dash='-';dash");
        let out = regexp_replace(&mut r.vm, &mut host, empty_rx, &[ab, dash]).expect("replace"); assert_eq!(text(&r.vm, out), "-a-b-");
        let iter = regexp_match_all(&mut r.vm, &mut host, rx, &[input]).expect("matchAll");
        let next = prop(&mut r.vm, &mut host, iter, "next").expect("next");
        let mut matches = Vec::new();
        loop {
            let step = r.vm.call_value(next, iter, &[], &mut host).expect("step");
            let done = prop(&mut r.vm, &mut host, step, "done").expect("done");
            if to_bool(&r.vm, done) { break; }
            let value = prop(&mut r.vm, &mut host, step, "value").expect("value");
            matches.push(text(&r.vm, item(&r.vm, value, 0)));
        }
        assert_eq!(matches, vec!["ab", "a"]);
    }
    #[test]
    #[rustfmt::skip]
    fn symbol_replace_custom_results_guard_slices() {
        check("var args;var r=/./;r.exec=function(){return [];};r[Symbol.replace]('foo',function(){args=arguments;});[args.length,args[0],args[1],args[2]].join('|')", "3|undefined|0|foo");
        check("var r=/./;r.exec=function(){return {length:4,index:0,3:{toString:function(){return 'toString value';}}}};r[Symbol.replace]('','foo[$3]bar')", "foo[toString value]bar");
        check("var r=/./;r.exec=function(){return {length:1,0:{toString:function(){return 'toString value';}},index:0}};r[Symbol.replace]('','foo[$&]bar')", "foo[toString value]bar");
        check("var r=/./;r.exec=function(){return {length:1,0:'longer than input',index:2}};r[Symbol.replace]('ab','')", "ab");
        check("var sr=RegExp.prototype[Symbol.replace];[sr.call(/(\\w)(\\d)/g,'x1y2','$2$1'),sr.call(/(?:)/g,'ab','-'),sr.call(/a/,'aa','<$&>'),sr.call(/b/,'abc','[$`|$&|$\\'|$$]')].join('|')", "1x2y|-a-b-|<a>a|a[a|b|c|$]c");
    }
    #[test]
    fn boa_regexp_style_workload() {
        check("(function(){var text='id=10 name=alpha; id=20 name=beta; id=30 name=gamma';var itemRe=new RegExp('id=(\\\\d+)\\\\s+name=(\\\\w+)','g');var wordRe=new RegExp('^[a-z]+$');var count=0,sum=0,tags='';var m;while((m=itemRe.exec(text))!==null){count++;sum+=Number(m[1]);if(wordRe.test(m[2]))tags=tags+m[2].slice(0,1);if(m.index<0)sum=-1;}var dup=/(?<key>\\w+)=(\\d+)/d.exec('port=8080');return count+'|'+sum+'|'+tags+'|'+itemRe.lastIndex+'|'+dup.groups.key+'|'+dup.indices[2][0]+','+dup.indices[2][1]+'|'+wordRe.test('no')+'|'+dup.index;})()", "3|60|abg|0|port|5,9|true|0");
    }
    #[test]
    #[rustfmt::skip]
    fn symbol_methods_installed_and_dispatch() {
        check("[Symbol.match, Symbol.matchAll, Symbol.replace, Symbol.search, Symbol.split].map(function(s) { return typeof RegExp.prototype[s]; }).join('|')", "function|function|function|function|function");
        check("var r = /a(b)?/g; var m = RegExp.prototype[Symbol.match].call(r, 'ab a'); [m.length, m[0], m[1]].join('|')", "2|ab|a");
        check("var r = /b/; [RegExp.prototype[Symbol.search].call(r, 'abc'), RegExp.prototype[Symbol.replace].call(r, 'abc', 'X')].join('|')", "1|aXc");
        check("var s = /[, ]+/; RegExp.prototype[Symbol.split].call(s, 'a, b c').join('|')", "a|b|c");
        check("var t = /a/g; var it = RegExp.prototype[Symbol.matchAll].call(t, 'aa'); var out = []; var step = it.next(); while (!step.done) { out.push(step.value[0]); step = it.next(); } out.join('|')", "a|a");
        check("var fn = function(m, d, o) { return d + ':' + o; }; RegExp.prototype[Symbol.replace].call(/(\\d+)/, 'x12', fn)", "x12:1");
        check("var d = Object.getOwnPropertyDescriptor(RegExp.prototype, Symbol.replace); [d.writable, d.enumerable, d.configurable, RegExp.prototype[Symbol.replace].name, RegExp.prototype[Symbol.replace].length].join('|')", "true|false|true|[Symbol.replace]|2");
        check("var d = Object.getOwnPropertyDescriptor(RegExp.prototype, Symbol.match); [d.writable, d.enumerable, d.configurable, RegExp.prototype[Symbol.match].name, RegExp.prototype[Symbol.match].length].join('|')", "true|false|true|[Symbol.match]|1");
    }
}
