// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Own property key listing in specification order: indices, string names, then symbols.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::{Host, MAX_ARRAY_MATERIALIZE_LEN, R, arg, err, make_array_owned, with_roots};
use crate::cold_sort::cold_sort_u32;
use crate::error::ErrorKind;
use crate::heap::{DenseView, ElementsKind, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::Vm;

use super::imp::{KeyKind, complete, is_proxy_header, key_value, keys_of, nn};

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
            Self::Values(out) => out.push(key_value(vm, KeyKind::Index(index))),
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
}

/// One own-property atom, classified for listing.
enum SlotClass {
    Hidden,
    Symbol(Atom),
    Index(u32),
    Name(Atom),
}

/// Classifies an own-property atom into a hidden slot, a symbol, an array index or a name.
#[inline]
fn classify_slot(vm: &Vm, atom: Atom) -> SlotClass {
    if crate::vm::is_private_atom(atom) {
        return SlotClass::Hidden;
    }
    if atom.is_symbol() {
        return SlotClass::Symbol(atom);
    }
    if let Some(index) = vm.atoms.index_of(atom) {
        return SlotClass::Index(index);
    }
    SlotClass::Name(atom)
}

/// Returns the visible symbol of a symbol-keyed atom, if it names a user symbol.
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

/// Visits the own slots of a shape or dictionary that pass the enumerable filter, newest first
/// for shapes and in insertion order for dictionaries. `visit` returns false to stop, and the
/// result is the number of slots visited.
fn walk_listed_slots(
    vm: &mut Vm,
    header: ObjHeader,
    enumerable: bool,
    visit: &mut impl FnMut(&mut Vm, Atom, PropertyFlags) -> bool,
) -> u64 {
    let mut scanned = 0u64;
    if header.shape == ShapeId::DICT {
        let slots = vm
            .heap
            .dicts
            .get_raw(header.aux)
            .map_or(0, |dict| dict.slots().len());
        for index in 0..slots {
            let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
                break;
            };
            let Some(entry) = dict.slots().get(index) else {
                break;
            };
            let (atom, flags) = (entry.atom, entry.flags);
            if atom == Atom::INVALID || !listed_flags(flags, enumerable) {
                continue;
            }
            scanned += 1;
            if !visit(vm, atom, flags) {
                break;
            }
        }
        return scanned;
    }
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
        if !visit(vm, atom, flags) {
            break;
        }
    }
    scanned
}

/// The own slots of a shape or dictionary that pass the enumerable filter, split by kind.
pub(super) struct Classified {
    pub(super) listed: SmallVec<[u32; 8]>,
    pub(super) names: SmallVec<[Atom; 16]>,
    symbols: SmallVec<[Atom; 16]>,
    scanned: u64,
}

impl Classified {
    /// Splits the own slots of a shape or dictionary that pass the enumerable filter. A shape is
    /// read newest first, so its names and symbols come out in reverse creation order.
    pub(super) fn collect(
        vm: &mut Vm,
        header: ObjHeader,
        enumerable: bool,
        filter: KeyFilter,
    ) -> Self {
        let mut found = Self {
            listed: SmallVec::new(),
            names: SmallVec::new(),
            symbols: SmallVec::new(),
            scanned: 0,
        };
        let scanned = walk_listed_slots(
            vm,
            header,
            enumerable,
            &mut |vm: &mut Vm, atom: Atom, _: PropertyFlags| {
                if filter == KeyFilter::SymbolsOnly {
                    if visible_symbol(atom).is_some() {
                        found.symbols.push(atom);
                    }
                    return true;
                }
                match classify_slot(vm, atom) {
                    SlotClass::Hidden => {}
                    SlotClass::Symbol(atom) => {
                        if filter == KeyFilter::All && !enumerable {
                            found.symbols.push(atom);
                        }
                    }
                    SlotClass::Index(index) => found.listed.push(index),
                    SlotClass::Name(atom)
                        if header.kind == ObjectKind::Array && atom == Atom::LENGTH => {}
                    SlotClass::Name(atom) => found.names.push(atom),
                }
                true
            },
        );
        found.scanned = scanned;
        found
    }
}

/// Lists a plain shaped ordinary object without elements straight into the sink.
fn try_plain_ordinary(
    vm: &mut Vm,
    header: ObjHeader,
    enumerable: bool,
    charge: bool,
    filter: KeyFilter,
    out: &mut OwnKeySink<'_>,
) -> R<bool> {
    let mut found = Classified::collect(vm, header, enumerable, filter);
    if !found.listed.is_empty() {
        return Ok(false);
    }
    if charge && let Err(error) = vm.charge_work(found.scanned * crate::vm::ELEMENT_ACCESS_WORK) {
        return Err(error);
    }
    found.names.reverse();
    found.symbols.reverse();
    for atom in found.names.into_iter().chain(found.symbols) {
        out.push_atom(vm, atom);
    }
    Ok(true)
}

/// Lists only visible symbols, scanning the shape or dictionary without touching elements.
#[optimize(size)]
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
    let mut found = Classified::collect(vm, header, enumerable, KeyFilter::SymbolsOnly);
    if header.shape != ShapeId::DICT {
        found.symbols.reverse();
    }
    if charge && let Err(error) = vm.charge_work(found.scanned * crate::vm::ELEMENT_ACCESS_WORK) {
        return Err(error);
    }
    for atom in found.symbols {
        out.push_atom(vm, atom);
    }
    Ok(())
}

/// Adds the present element indices to `listed`, or returns the dense length when no hole
/// needs a list, together with the number of element slots to charge for.
fn element_indices(vm: &Vm, header: ObjHeader, listed: &mut SmallVec<[u32; 8]>) -> (u32, u64) {
    let Some(kind) = header
        .elements
        .and_then(|elements| vm.heap.elements.get(elements))
    else {
        return (0, 0);
    };
    if let ElementsKind::Sparse(map) = kind {
        let present = map.iter().filter(|(_, value)| !value.is_empty());
        listed.extend(present.map(|(index, _)| *index));
        return (0, map.len() as u64);
    }
    let Some(dense) = kind.as_dense() else {
        return (0, 0);
    };
    let slots = dense.len() as u64;
    if let DenseView::Values(values) = dense
        && values.iter().any(|value| value.is_empty())
    {
        let present = values
            .iter()
            .enumerate()
            .filter(|(_, value)| !value.is_empty());
        listed.extend(present.map(|(index, _)| index as u32));
        return (0, slots);
    }
    (dense.len() as u32, slots)
}

/// Writes every own key of an object that is neither a proxy nor a host object into `out`.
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

    let mut found = Classified::collect(vm, header, enumerable, filter);
    if header.shape != ShapeId::DICT {
        found.names.reverse();
        found.symbols.reverse();
    }
    let Classified {
        mut names,
        mut symbols,
        mut listed,
        scanned,
    } = found;
    let typed_count = crate::builtins::reflect::own_index_count(vm, id);
    let mut dense = typed_count.unwrap_or(0);
    let slots = if let Some(count) = typed_count {
        u64::from(count)
    } else {
        let (dense_len, slots) = element_indices(vm, header, &mut listed);
        dense = dense_len;
        slots
    };
    if charge {
        vm.charge_work((slots + scanned) * crate::vm::ELEMENT_ACCESS_WORK)?;
    }
    if header.kind == ObjectKind::Arguments {
        listed.extend(crate::vm::arguments::mapped_indices(vm, id));
    }
    if !listed.is_empty() {
        listed.extend(0..std::mem::take(&mut dense));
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
fn push_leading_names(
    vm: &mut Vm,
    kind: ObjectKind,
    names: &mut SmallVec<[Atom; 16]>,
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
    if u64::from(len) > MAX_ARRAY_MATERIALIZE_LEN {
        return Err(err(ErrorKind::RangeError, "Invalid array length"));
    }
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

/// Lists the own string names or the own symbols of `target`, whichever `symbols` selects.
#[optimize(size)]
fn own_key_values(vm: &mut Vm, host: Host<'_>, target: Value, symbols: bool) -> R<Value> {
    let target = nn(target)?;
    let Some(id) = target.as_object() else {
        if symbols {
            return make_array_owned(vm, Vec::new());
        }
        return string_primitive_names(vm, target);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host || is_proxy_header(header) {
        return values_from_keys(vm, host, target, symbols);
    }
    if !symbols {
        crate::builtins::typed_array::view::sync_view_buffer(vm, host, id);
    }
    let filter = if symbols {
        KeyFilter::SymbolsOnly
    } else {
        KeyFilter::StringsOnly
    };
    with_roots(vm, |vm| {
        let mut values = Vec::new();
        own_keys_into(vm, id, false, false, filter, &mut values)?;
        make_array_owned(vm, values)
    })
}

/// Implements `Object.getOwnPropertyNames` and `Object.getOwnPropertySymbols`.
pub(crate) fn get_names(vm: &mut Vm, host: Host<'_>, args: &[Value], symbols: bool) -> R<Value> {
    own_key_values(vm, host, arg(args, 0), symbols)
}

/// Returns an empty array for primitives and shaped objects without visible own symbols.
/// Nullish inputs, proxies, host objects, dictionaries, and symbol-bearing shapes fall back.
#[inline(never)]
#[optimize(size)]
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
