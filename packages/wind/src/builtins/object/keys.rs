// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Own property key listing in specification order: indices, string names, then symbols.
//! Shared by the fast paths and the generic enumerator.

use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::{Host, R, arg, err, make_array_owned, with_roots};
use crate::cold_sort::cold_sort_u32;
use crate::error::ErrorKind;
use crate::heap::{DenseView, ElementsKind, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::Vm;

use super::imp::{KeyKind, complete, is_proxy_header, key_value, keys_of, nn, parse_index_string};

pub(crate) trait OwnKeyTarget {
    fn sink(&mut self) -> OwnKeySink<'_>;
}

impl OwnKeyTarget for Vec<Value> {
    #[inline]
    fn sink(&mut self) -> OwnKeySink<'_> {
        OwnKeySink::Values(self)
    }
}

impl OwnKeyTarget for Vec<KeyKind> {
    #[inline]
    fn sink(&mut self) -> OwnKeySink<'_> {
        OwnKeySink::Kinds(self)
    }
}

/// Which own keys a listing keeps.
/// `StringsOnly` and `SymbolsOnly` restrict the listing; `All` keeps both.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyFilter {
    StringsOnly,
    SymbolsOnly,
    All,
}

pub(crate) enum OwnKeySink<'a> {
    Values(&'a mut Vec<Value>),
    Kinds(&'a mut Vec<KeyKind>),
}

impl OwnKeySink<'_> {
    #[inline]
    fn push_index(&mut self, vm: &mut Vm, index: u32) {
        match self {
            Self::Values(out) => out.push(decimal_key(vm, index)),
            Self::Kinds(out) => out.push(KeyKind::Index(index)),
        }
    }
    #[inline]
    fn push_atom(&mut self, vm: &mut Vm, atom: Atom) {
        match self {
            Self::Values(out) => out.push(crate::vm::atom_key_value(vm, atom)),
            Self::Kinds(out) => out.push(KeyKind::Atom(atom)),
        }
    }
    #[inline]
    fn push_symbol(&mut self, symbol: SymbolId) {
        match self {
            Self::Values(out) => out.push(Value::from_symbol(symbol)),
            Self::Kinds(out) => out.push(KeyKind::Atom(Atom::from_symbol(symbol))),
        }
    }
    #[inline]
    fn mark(&self) -> usize {
        match self {
            Self::Values(out) => out.len(),
            Self::Kinds(out) => out.len(),
        }
    }
    #[inline]
    fn truncate(&mut self, len: usize) {
        match self {
            Self::Values(out) => out.truncate(len),
            Self::Kinds(out) => out.truncate(len),
        }
    }
    #[inline]
    fn reverse_from(&mut self, start: usize) {
        match self {
            Self::Values(out) => out[start..].reverse(),
            Self::Kinds(out) => out[start..].reverse(),
        }
    }
}

fn element_slots(vm: &Vm, header: ObjHeader) -> u64 {
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        return u64::from(header.aux_u32);
    }
    let Some(elements) = header.elements else {
        return 0;
    };
    match vm.heap.elements.get(elements) {
        Some(ElementsKind::Sparse(map)) => map.len() as u64,
        Some(kind) => u64::from(kind.len()),
        None => 0,
    }
}

fn decimal_key(vm: &mut Vm, index: u32) -> Value {
    let mut digits = [0u8; 10];
    let mut start = digits.len();
    let mut rest = index;
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    Value::from_string(vm.heap.strings.intern_latin1(&digits[start..]))
}

/// Returns the array index an atom names, rejecting names that cannot be digits.
/// Non-digit first bytes and symbols skip the index parse.
#[inline]
fn atom_index(vm: &Vm, atom: Atom) -> Option<u32> {
    if atom.is_symbol() {
        return None;
    }
    let text = vm.atoms.resolve(atom)?;
    match text.as_bytes().first().copied() {
        Some(byte) if byte.is_ascii_digit() => parse_index_string(text),
        _ => None,
    }
}

/// Returns the visible symbol of a symbol-keyed atom, if it names a user symbol.
/// Private symbols are hidden from own-key listings.
#[inline]
fn visible_symbol(atom: Atom) -> Option<SymbolId> {
    if !atom.is_symbol() || crate::vm::is_private_atom(atom) {
        return None;
    }
    atom.symbol_id()
}

fn listed_flags(flags: PropertyFlags, enumerable: bool) -> bool {
    !enumerable || flags.contains(PropertyFlags::ENUMERABLE)
}

struct KeyCollector<'a> {
    vm: &'a Vm,
    kind: ObjectKind,
    filter: KeyFilter,
    enumerable: bool,
    names: SmallVec<[Atom; 8]>,
    symbols: SmallVec<[Atom; 8]>,
    listed: SmallVec<[u32; 8]>,
    scanned: u64,
}

impl KeyCollector<'_> {
    fn push(&mut self, atom: Atom) {
        self.scanned += 1;
        if crate::vm::is_private_atom(atom) {
            return;
        }
        if atom.is_symbol() {
            if self.filter == KeyFilter::All && !self.enumerable {
                self.symbols.push(atom);
            }
            return;
        }
        if let Some(index) = atom_index(self.vm, atom) {
            self.listed.push(index);
            return;
        }
        if self.kind == ObjectKind::Array && atom == Atom::LENGTH {
            return;
        }
        self.names.push(atom);
    }
}

/// Lists a plain shaped ordinary object without elements straight into the sink.
/// Returns false when an index key forces the general sorted path.
fn try_plain_ordinary(
    vm: &mut Vm,
    header: ObjHeader,
    enumerable: bool,
    charge: bool,
    filter: KeyFilter,
    out: &mut OwnKeySink<'_>,
) -> R<bool> {
    let start = out.mark();
    let include_symbols = filter == KeyFilter::All && !enumerable;
    let mut symbols: Option<SmallVec<[Atom; 8]>> = None;
    let mut scanned = 0u64;
    let mut cursor = header.shape;
    while cursor.is_dynamic() {
        let Some(data) = vm.heap.shapes.shape(cursor) else {
            break;
        };
        let atom = data.last_atom();
        let flags = data.last_slot().flags;
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        if !listed_flags(flags, enumerable) {
            continue;
        }
        scanned += 1;
        if crate::vm::is_private_atom(atom) {
            continue;
        }
        if atom.is_symbol() {
            if include_symbols {
                symbols.get_or_insert_with(SmallVec::new).push(atom);
            }
            continue;
        }
        if atom_index(vm, atom).is_some() {
            out.truncate(start);
            return Ok(false);
        }
        out.push_atom(vm, atom);
    }
    if charge && let Err(error) = vm.charge_work(scanned * crate::vm::ELEMENT_ACCESS_WORK) {
        out.truncate(start);
        return Err(error);
    }
    out.reverse_from(start);
    if let Some(mut symbols) = symbols {
        symbols.reverse();
        for atom in symbols {
            out.push_atom(vm, atom);
        }
    }
    Ok(true)
}

/// Lists only visible symbols, scanning the shape or dictionary without touching elements.
/// Work is charged after scanning and rolled back if the budget is exceeded.
fn symbols_into_sink(
    vm: &mut Vm,
    header: ObjHeader,
    enumerable: bool,
    charge: bool,
    out: &mut OwnKeySink<'_>,
) -> R<()> {
    if header.shape != ShapeId::DICT && !vm.heap.shapes.has_symbol(header.shape) {
        return Ok(());
    }
    let start = out.mark();
    let mut scanned = 0u64;
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux) {
            for entry in dict.iter() {
                if !listed_flags(entry.flags, enumerable) {
                    continue;
                }
                scanned += 1;
                if let Some(symbol) = visible_symbol(entry.atom) {
                    out.push_symbol(symbol);
                }
            }
        }
    } else {
        let mut cursor = header.shape;
        while cursor.is_dynamic() {
            let Some(data) = vm.heap.shapes.shape(cursor) else {
                break;
            };
            let atom = data.last_atom();
            let flags = data.last_slot().flags;
            cursor = data.parent().unwrap_or(ShapeId::EMPTY);
            if !listed_flags(flags, enumerable) {
                continue;
            }
            scanned += 1;
            if let Some(symbol) = visible_symbol(atom) {
                out.push_symbol(symbol);
            }
        }
        out.reverse_from(start);
    }
    if charge && let Err(error) = vm.charge_work(scanned * crate::vm::ELEMENT_ACCESS_WORK) {
        out.truncate(start);
        return Err(error);
    }
    Ok(())
}

/// Adds the present element indices to `listed`, or returns the length of storage without
/// holes, which needs no list.
fn element_indices(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    listed: &mut SmallVec<[u32; 8]>,
) -> u32 {
    if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let len = header.aux_u32;
        let present = || (0..len).filter(|&i| !vm.heap.inline_value(id, i as u8).is_empty());
        if present().count() as u32 == len {
            return len;
        }
        listed.extend(present());
        return 0;
    }
    let Some(kind) = header
        .elements
        .and_then(|elements| vm.heap.elements.get(elements))
    else {
        return 0;
    };
    if let ElementsKind::Sparse(map) = kind {
        let present = map.iter().filter(|(_, value)| !value.is_empty());
        listed.extend(present.map(|(index, _)| *index));
        return 0;
    }
    let Some(dense) = kind.as_dense() else {
        return 0;
    };
    if let DenseView::Values(values) = dense
        && values.iter().any(|value| value.is_empty())
    {
        let present = values
            .iter()
            .enumerate()
            .filter(|(_, value)| !value.is_empty());
        listed.extend(present.map(|(index, _)| index as u32));
        return 0;
    }
    dense.len() as u32
}

/// Writes every own key of an object that is neither a proxy nor a host object into `out`.
/// Indices come first, then string names, then symbols in specification order.
#[inline]
pub(crate) fn own_keys_into<S: OwnKeyTarget>(
    vm: &mut Vm,
    id: ObjectId,
    enumerable: bool,
    charge: bool,
    filter: KeyFilter,
    out: &mut S,
) -> R<()> {
    let mut sink = out.sink();
    own_keys_into_sink(vm, id, enumerable, charge, filter, &mut sink)
}

fn own_keys_into_sink(
    vm: &mut Vm,
    id: ObjectId,
    enumerable: bool,
    charge: bool,
    filter: KeyFilter,
    out: &mut OwnKeySink<'_>,
) -> R<()> {
    if !enumerable {
        complete(vm, id)?;
    } else if vm.heap.kind_of(id) == ObjectKind::BoxedString {
        crate::builtins::boxed_string::store_characters(vm, id)?;
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return Ok(());
    }
    if filter == KeyFilter::SymbolsOnly {
        return symbols_into_sink(vm, header, enumerable, charge, out);
    }
    if header.kind == ObjectKind::Ordinary
        && header.elements.is_none()
        && header.shape != ShapeId::DICT
        && !is_proxy_header(header)
        && try_plain_ordinary(vm, header, enumerable, charge, filter, out)?
    {
        return Ok(());
    }

    let mut collector = KeyCollector {
        vm,
        kind: header.kind,
        filter,
        enumerable,
        names: SmallVec::new(),
        symbols: SmallVec::new(),
        listed: SmallVec::new(),
        scanned: 0,
    };
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux) {
            for entry in dict.iter() {
                if listed_flags(entry.flags, enumerable) {
                    collector.push(entry.atom);
                }
            }
        }
    } else {
        let mut cursor = header.shape;
        while cursor.is_dynamic() {
            let Some(data) = vm.heap.shapes.shape(cursor) else {
                break;
            };
            let atom = data.last_atom();
            let flags = data.last_slot().flags;
            cursor = data.parent().unwrap_or(ShapeId::EMPTY);
            if listed_flags(flags, enumerable) {
                collector.push(atom);
            }
        }
        collector.names.reverse();
        collector.symbols.reverse();
    }
    let KeyCollector {
        mut names,
        mut symbols,
        mut listed,
        scanned,
        ..
    } = collector;
    let typed_count = crate::builtins::reflect::own_index_count(vm, id);
    if charge {
        let slots = typed_count.map_or_else(|| element_slots(vm, header), u64::from);
        vm.charge_work((slots + scanned) * crate::vm::ELEMENT_ACCESS_WORK)?;
    }

    let mut dense = typed_count.unwrap_or_else(|| element_indices(vm, id, header, &mut listed));
    if header.kind == ObjectKind::Arguments {
        listed.extend(crate::vm::arguments::mapped_indices(vm, id));
    }
    if !listed.is_empty() {
        listed.extend(0..core::mem::take(&mut dense));
        if !listed.is_sorted_by(|left, right| left < right) {
            cold_sort_u32(&mut listed, &mut |left, right| left.cmp(&right));
            listed.dedup();
        }
    }
    if enumerable && header.kind == ObjectKind::Arguments {
        listed.retain(|&mut index| {
            crate::vm::arguments::mapped_props(vm, id, index)
                .is_none_or(|(flags, _)| flags.contains(PropertyFlags::ENUMERABLE))
        });
    }
    for index in (0..dense).chain(listed) {
        out.push_index(vm, index);
    }
    if !enumerable {
        push_leading_names(vm, header.kind, &mut names, out);
        names.append(&mut symbols);
    }
    for atom in names {
        out.push_atom(vm, atom);
    }
    Ok(())
}

/// Built-in names come first even when they were stored after the properties a script added.
/// Only the names the object kind always lists are forced ahead.
fn push_leading_names(
    vm: &mut Vm,
    kind: ObjectKind,
    names: &mut SmallVec<[Atom; 8]>,
    out: &mut OwnKeySink<'_>,
) {
    let leading: &[&str] = match kind {
        ObjectKind::Array => &["length"],
        ObjectKind::RegExp => &["lastIndex"],
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => &["length", "name"],
        _ => return,
    };
    let always = matches!(kind, ObjectKind::Array | ObjectKind::RegExp);
    for name in leading {
        let atom = vm.atoms.intern(name);
        let stored = names.iter().position(|&name| name == atom);
        if let Some(position) = stored {
            names.remove(position);
        }
        if always || stored.is_some() {
            out.push_atom(vm, atom);
        }
    }
}

/// Returns all own keys in specification order.
/// Proxies and host objects take their own trap path.
pub(crate) fn own_keys(vm: &mut Vm, id: ObjectId) -> Vec<KeyKind> {
    let mut keys = Vec::new();
    let _ = own_keys_into(vm, id, false, false, KeyFilter::All, &mut keys);
    keys
}

fn values_from_keys(vm: &mut Vm, host: Host<'_>, target: Value, symbols: bool) -> R<Value> {
    let keys = keys_of(vm, host, target, symbols)?;
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(keys.len());
        for key in keys {
            let value = key_value(vm, key);
            vm.root_temp(value);
            values.push(value);
        }
        make_array_owned(vm, values)
    })
}

fn string_primitive_names(vm: &mut Vm, target: Value) -> R<Value> {
    let Some(string_id) = target.as_string() else {
        return make_array_owned(vm, Vec::new());
    };
    let len = vm.heap.strings.len(string_id);
    vm.charge_work(u64::from(len))?;
    with_roots(vm, |vm| {
        let mut values = Vec::new();
        if values.try_reserve_exact(len as usize + 1).is_err() {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        for index in 0..len {
            let value = key_value(vm, KeyKind::Index(index));
            vm.root_temp(value);
            values.push(value);
        }
        let length = key_value(vm, KeyKind::Atom(Atom::LENGTH));
        vm.root_temp(length);
        values.push(length);
        make_array_owned(vm, values)
    })
}

fn own_name_values(vm: &mut Vm, host: Host<'_>, target: Value) -> R<Value> {
    let target = nn(target)?;
    let Some(id) = target.as_object() else {
        return string_primitive_names(vm, target);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host || is_proxy_header(header) {
        return values_from_keys(vm, host, target, false);
    }
    crate::builtins::typed_array::view::sync_view_buffer(vm, host, id);
    with_roots(vm, |vm| {
        let mut values = Vec::new();
        own_keys_into(vm, id, false, false, KeyFilter::StringsOnly, &mut values)?;
        make_array_owned(vm, values)
    })
}

fn collect_symbol_values(vm: &mut Vm, id: ObjectId, values: &mut Vec<Value>) -> R<()> {
    complete(vm, id)?;
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return Ok(());
    }
    let mut sink = OwnKeySink::Values(values);
    symbols_into_sink(vm, header, false, true, &mut sink)
}

fn own_symbol_values(vm: &mut Vm, host: Host<'_>, target: Value) -> R<Value> {
    let target = nn(target)?;
    let Some(id) = target.as_object() else {
        return make_array_owned(vm, Vec::new());
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host || is_proxy_header(header) {
        return values_from_keys(vm, host, target, true);
    }
    with_roots(vm, |vm| {
        let mut values = Vec::new();
        collect_symbol_values(vm, id, &mut values)?;
        make_array_owned(vm, values)
    })
}

/// Implements `Object.getOwnPropertyNames` and `Object.getOwnPropertySymbols`.
/// Primitives and proxy or host objects use the general key path.
pub(crate) fn get_names(vm: &mut Vm, host: Host<'_>, args: &[Value], symbols: bool) -> R<Value> {
    let target = arg(args, 0);
    if symbols {
        own_symbol_values(vm, host, target)
    } else {
        own_name_values(vm, host, target)
    }
}

/// Returns an empty array for primitives and shaped objects without visible own symbols.
/// Nullish inputs, proxies, host objects, dictionaries, and symbol-bearing shapes fall back.
#[inline(never)]
pub(crate) fn get_own_property_symbols_shortcut(vm: &mut Vm, argc: u8, first: Value) -> Value {
    if argc == 0 || first.is_nullish() {
        return Value::EMPTY;
    }
    let Some(id) = first.as_object() else {
        return crate::vm::new_array(vm, ElementsKind::Empty);
    };
    let Some((word0, _, word3)) = vm.heap.array_header_words(id) else {
        return Value::EMPTY;
    };
    let kind = (word3 >> 16) & 0xFF;
    let shape = ShapeId(word0 as u32);
    if kind == ObjectKind::Proxy as u64
        || kind == ObjectKind::Host as u64
        || (shape != ShapeId::EMPTY && shape != ShapeId::DENSE_ARRAY && !shape.is_dynamic())
    {
        return Value::EMPTY;
    }
    if vm.heap.shapes.has_symbol(shape) {
        return Value::EMPTY;
    }
    crate::vm::new_array(vm, ElementsKind::Empty)
}

#[cfg(test)]
mod tests {
    fn check(source: &str, expected: &str) {
        let actual = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, expected, "{source}");
    }

    #[test]
    fn symbols_keep_creation_order_across_indices_and_strings() {
        check(
            r#"(() => {
              const s1 = Symbol("s1"), s2 = Symbol("s2");
              const o = { b: 1 };
              o[2] = 2;
              o[s1] = 3;
              o.a = 4;
              o[1] = 5;
              o[s2] = 6;
              const label = (k) => typeof k === "symbol" ? k.description : k;
              return [
                Object.getOwnPropertyNames(o).join(","),
                Object.getOwnPropertySymbols(o).map((s) => s.description).join(","),
                Reflect.ownKeys(o).map(label).join(","),
              ].join("|");
            })()"#,
            "1,2,b,a|s1,s2|1,2,b,a,s1,s2",
        );
    }

    #[test]
    fn dictionary_objects_list_names_and_symbols_in_insertion_order() {
        check(
            r#"(() => {
              const s1 = Symbol("s1"), s2 = Symbol("s2");
              const o = {};
              Object.defineProperty(o, "g", {
                get() { return 1; }, enumerable: false, configurable: true,
              });
              o[s1] = 1;
              o.b = 2;
              o[0] = 3;
              o[s2] = 4;
              Object.defineProperty(o, "h", { value: 5, enumerable: false });
              const label = (k) => typeof k === "symbol" ? k.description : k;
              return [
                Object.getOwnPropertyNames(o).join(","),
                Object.getOwnPropertySymbols(o).map((s) => s.description).join(","),
                Reflect.ownKeys(o).map(label).join(","),
                Object.keys(o).join(","),
              ].join("|");
            })()"#,
            "0,g,b,h|s1,s2|0,g,b,h,s1,s2|0,b",
        );
    }

    #[test]
    fn arrays_keep_length_first_and_list_symbols_last() {
        check(
            r#"(() => {
              const s = Symbol("s");
              const a = [10, 20];
              a[s] = 1;
              a.extra = 2;
              const label = (k) => typeof k === "symbol" ? k.description : k;
              return [
                Object.getOwnPropertyNames(a).join(","),
                Object.getOwnPropertySymbols(a).map((x) => x.description).join(","),
                Reflect.ownKeys(a).map(label).join(","),
                Object.keys(a).join(","),
              ].join("|");
            })()"#,
            "0,1,length,extra|s|0,1,length,extra,s|0,1,extra",
        );
    }

    #[test]
    fn non_enumerable_properties_appear_only_where_specified() {
        check(
            r#"(() => {
              const s1 = Symbol("s1"), s2 = Symbol("s2");
              const o = {};
              Object.defineProperty(o, "hidden", { value: 1, enumerable: false });
              o.visible = 2;
              Object.defineProperty(o, s1, { value: 3, enumerable: false });
              Object.defineProperty(o, s2, { value: 4, enumerable: true });
              const label = (k) => typeof k === "symbol" ? k.description : k;
              return [
                Object.getOwnPropertyNames(o).join(","),
                Object.getOwnPropertySymbols(o).map((s) => s.description).join(","),
                Object.keys(o).join(","),
                Reflect.ownKeys(o).map(label).join(","),
              ].join("|");
            })()"#,
            "hidden,visible|s1,s2|visible|hidden,visible,s1,s2",
        );
    }

    #[test]
    fn proxy_own_keys_trap_order_is_kept_for_names_and_symbols() {
        check(
            r#"(() => {
              const s = Symbol("s");
              const target = { a: 1, [s]: 2 };
              const p = new Proxy(target, { ownKeys() { return [s, "a"]; } });
              const label = (k) => typeof k === "symbol" ? k.description : k;
              return [
                Object.getOwnPropertyNames(p).join(","),
                Object.getOwnPropertySymbols(p).map((x) => x.description).join(","),
                Reflect.ownKeys(p).map(label).join(","),
              ].join("|");
            })()"#,
            "a|s|s,a",
        );
    }

    #[test]
    fn symbol_for_reuses_registered_symbols_on_hit_and_miss() {
        check(
            r#"(() => {
              const s1 = Symbol.for("app.key");
              const s2 = Symbol.for("app.key");
              const s3 = Symbol.for("other.key");
              return [
                s1 === s2,
                s1 === s3,
                Symbol.for("app.key") === s1,
                s1.description,
                Symbol.keyFor(s1),
                Symbol.keyFor(s3),
                Symbol.keyFor(Symbol("local")) === undefined,
              ].join("|");
            })()"#,
            "true|false|true|app.key|app.key|other.key|true",
        );
    }

    #[test]
    fn private_symbols_stay_hidden_from_symbol_listings() {
        check(
            r#"(() => {
              class C { x = 1; }
              const proto = C.prototype;
              return [
                Object.getOwnPropertySymbols(proto).length,
                Reflect.ownKeys(proto).filter((k) => typeof k === "symbol").length,
              ].join("|");
            })()"#,
            "0|0",
        );
    }

    #[test]
    fn get_own_property_symbols_shortcut_handles_empty_primitives_symbols_and_deletes() {
        let source = r#"(() => {
          const out = [];
          const u = { id: 1, name: "Ann", tags: [] };
          const hidden = Object.defineProperty({}, "h", { value: 1 });
          const emptyCases = [
            u, {}, [1, 2], Object.create(null), () => {}, hidden,
            1, "abc", true, Symbol("s"), 1n,
          ];
          out.push(String(emptyCases.every((v) => {
            const r = Object.getOwnPropertySymbols(v);
            return Array.isArray(r) && r.length === 0;
          })));

          const errs = [];
          for (const fn of [
            () => Object.getOwnPropertySymbols(),
            () => Object.getOwnPropertySymbols(null),
            () => Object.getOwnPropertySymbols(undefined),
            () => new Object.getOwnPropertySymbols({}),
          ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
          }
          out.push(errs.join(","));

          const s1 = Symbol("s1"), s2 = Symbol("s2");
          const o = { a: 1 };
          o[s1] = 10;
          Object.defineProperty(o, s2, { value: 20, enumerable: false, configurable: true });
          const beforeDel = Object.getOwnPropertySymbols(o).map((s) => s.description).join(",");
          delete o[s1];
          delete o[s2];
          const afterDel = Object.getOwnPropertySymbols(o).length;
          out.push(beforeDel + ":" + afterDel);

          const protoWithSym = { [s1]: 1 };
          const child = Object.create(protoWithSym);
          child.x = 2;
          out.push(String(Object.getOwnPropertySymbols(child).length));

          class Priv { #x = 1; #m() { return this.#x; } read() { return this.#m(); } }
          const privInst = new Priv();
          out.push([
            privInst.read(),
            Object.getOwnPropertySymbols(privInst).length,
            Object.getOwnPropertySymbols(Priv.prototype).length,
          ].join(","));

          const dictObj = {};
          for (let i = 0; i < 80; i++) dictObj["k" + i] = i;
          const dictEmpty = Object.getOwnPropertySymbols(dictObj).length;
          dictObj[s1] = 9;
          const dictOne = Object.getOwnPropertySymbols(dictObj).map((s) => s.description).join(",");
          out.push(dictEmpty + ":" + dictOne);

          const pr = new Proxy({ [s1]: 1, [s2]: 2 }, { ownKeys() { return [s2, "x", s1]; } });
          out.push(Object.getOwnPropertySymbols(pr).map((s) => s.description).join(","));

          const fresh = Object.getOwnPropertySymbols(u);
          fresh.push(99);
          out.push(String(Object.getOwnPropertySymbols(u).length));

          return out.join("|");
        })()"#;
        check(
            source,
            "true|TypeError,TypeError,TypeError,TypeError|s1,s2:0|0|1,0,0|0:s1|s2,s1|0",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            engine
                .eval_script(
                    "class Priv { #x = 1; } \
                     var u = { id: 1, name: 'Ann', tags: [] }, arr = [1, 2], priv = new Priv(); \
                     var delObj = { a: 1 }; const tmpSym = Symbol.toStringTag; \
                     delObj[tmpSym] = 1; delete delObj[tmpSym]; 0;",
                )
                .expect("setup");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let count = engine
                .eval_script(
                    "(() => { let n = 0; \
                     for (let i = 0; i < 32; i++) { \
                       n += Object.getOwnPropertySymbols(u).length; \
                       n += Object.getOwnPropertySymbols(arr).length; \
                       n += Object.getOwnPropertySymbols(42).length; \
                       n += Object.getOwnPropertySymbols(priv).length; \
                       n += Object.getOwnPropertySymbols(delObj).length; \
                     } return n; })()",
                )
                .expect("shortcut loop");
            assert_eq!(count, "0");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }
}
