// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Symbol` builtins, well-known symbols, and the global symbol registry.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::Vm;

use super::meta::{MethodImpl, define_method_native};
use super::object::{add_accessor, add_method, define_data, own_entry};
use super::{R, arg, ctor, err, fresh_object, sval, to_str, with_roots};

/// Well-known `Symbol.iterator` id.
pub(crate) const SYMBOL_ITERATOR: SymbolId = SymbolId(0);
/// Well-known `Symbol.asyncIterator` id.
pub(crate) const SYMBOL_ASYNC_ITERATOR: SymbolId = SymbolId(1);
/// Well-known `Symbol.toStringTag` id.
pub(crate) const SYMBOL_TO_STRING_TAG: SymbolId = SymbolId(2);
/// Well-known `Symbol.toPrimitive` id.
pub(crate) const SYMBOL_TO_PRIMITIVE: SymbolId = SymbolId(3);
/// Well-known `Symbol.hasInstance` id.
pub(crate) const SYMBOL_HAS_INSTANCE: SymbolId = SymbolId(4);
/// Well-known `Symbol.isConcatSpreadable` id.
pub(crate) const SYMBOL_IS_CONCAT_SPREADABLE: SymbolId = SymbolId(5);
/// Well-known `Symbol.species` id.
pub(crate) const SYMBOL_SPECIES: SymbolId = SymbolId(6);
/// Well-known `Symbol.match` id.
pub(crate) const SYMBOL_MATCH: SymbolId = SymbolId(7);
/// Well-known `Symbol.matchAll` id.
pub(crate) const SYMBOL_MATCH_ALL: SymbolId = SymbolId(8);
/// Well-known `Symbol.replace` id.
pub(crate) const SYMBOL_REPLACE: SymbolId = SymbolId(9);
/// Well-known `Symbol.search` id.
pub(crate) const SYMBOL_SEARCH: SymbolId = SymbolId(10);
/// Well-known `Symbol.split` id.
pub(crate) const SYMBOL_SPLIT: SymbolId = SymbolId(11);
/// Well-known `Symbol.unscopables` id.
pub(crate) const SYMBOL_UNSCOPABLES: SymbolId = SymbolId(12);
/// Well-known `Symbol.dispose` id.
pub(crate) const SYMBOL_DISPOSE: SymbolId = SymbolId(13);
/// Well-known `Symbol.asyncDispose` id.
pub(crate) const SYMBOL_ASYNC_DISPOSE: SymbolId = SymbolId(14);

const WELL_KNOWN: &[(&str, SymbolId, &str)] = &[
    ("iterator", SYMBOL_ITERATOR, "Symbol.iterator"),
    (
        "asyncIterator",
        SYMBOL_ASYNC_ITERATOR,
        "Symbol.asyncIterator",
    ),
    ("toStringTag", SYMBOL_TO_STRING_TAG, "Symbol.toStringTag"),
    ("toPrimitive", SYMBOL_TO_PRIMITIVE, "Symbol.toPrimitive"),
    ("hasInstance", SYMBOL_HAS_INSTANCE, "Symbol.hasInstance"),
    (
        "isConcatSpreadable",
        SYMBOL_IS_CONCAT_SPREADABLE,
        "Symbol.isConcatSpreadable",
    ),
    ("species", SYMBOL_SPECIES, "Symbol.species"),
    ("match", SYMBOL_MATCH, "Symbol.match"),
    ("matchAll", SYMBOL_MATCH_ALL, "Symbol.matchAll"),
    ("replace", SYMBOL_REPLACE, "Symbol.replace"),
    ("search", SYMBOL_SEARCH, "Symbol.search"),
    ("split", SYMBOL_SPLIT, "Symbol.split"),
    ("unscopables", SYMBOL_UNSCOPABLES, "Symbol.unscopables"),
    ("dispose", SYMBOL_DISPOSE, "Symbol.dispose"),
    ("asyncDispose", SYMBOL_ASYNC_DISPOSE, "Symbol.asyncDispose"),
];

/// Returns the well-known symbol named `name`, e.g. `"iterator"`, without reading the global.
pub fn well_known_symbol_value(name: &str) -> Option<Value> {
    WELL_KNOWN
        .iter()
        .find(|(key, _, _)| *key == name)
        .map(|(_, id, _)| Value::from_symbol(*id))
}

const REGISTRY_KEY: &str = "\u{0}ks_symbol_registry";

#[optimize(size)]
fn registry_object(vm: &mut Vm) -> ObjectId {
    if let Some(id) = vm.symbol_registry {
        return id;
    }
    let atom = vm.atoms.intern(REGISTRY_KEY);
    if let Some(value) = vm.hidden_global(atom)
        && let Some(id) = value.as_object()
    {
        vm.symbol_registry = Some(id);
        return id;
    }
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        None,
    );
    vm.declare_hidden(atom, Value::from_object(id));
    vm.symbol_registry = Some(id);
    id
}

#[optimize(size)]
fn well_known_name(id: SymbolId) -> Option<&'static str> {
    WELL_KNOWN
        .iter()
        .find(|(_, symbol, _)| *symbol == id)
        .map(|(_, _, name)| *name)
}

#[optimize(size)]
fn description_value(vm: &mut Vm, id: SymbolId) -> Value {
    if id.is_well_known() {
        return match well_known_name(id) {
            Some(name) => sval(vm, name),
            None => Value::UNDEFINED,
        };
    }
    vm.heap
        .symbol(id)
        .and_then(|data| data.description)
        .map_or(Value::UNDEFINED, Value::from_string)
}

/// Finds the key under which `symbol` is stored in the global symbol registry.
#[optimize(size)]
fn find_registry_key(vm: &mut Vm, symbol: SymbolId) -> Option<Value> {
    let registry = registry_object(vm);
    let header = vm.heap.header(registry);
    let mut found = None;
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux) {
            for entry in dict.iter() {
                if entry.value.as_symbol() == Some(symbol) {
                    found = Some(entry.atom);
                    break;
                }
            }
        }
    } else {
        let mut cursor = header.shape;
        while cursor.is_dynamic() {
            let Some((atom, slot, parent)) = vm
                .heap
                .shapes
                .shape(cursor)
                .map(|data| (data.last_atom(), data.last_slot(), data.parent()))
            else {
                break;
            };
            let raw = crate::vm::property::read_own_slot(vm, registry, header, slot.offset);
            let value = if slot.flags.is_accessor() {
                crate::vm::property::read_shaped_accessor(vm, slot.flags, raw).0
            } else {
                raw
            };
            if value.as_symbol() == Some(symbol) {
                found = Some(atom);
                break;
            }
            cursor = parent.unwrap_or(ShapeId::EMPTY);
        }
    }
    found.map(|atom| crate::vm::atom_key_value(vm, atom))
}

// Mirrors the boxed-wrapper tag used by `number::make_symbol_wrapper`.
const BOX_TAG_SYMBOL: u32 = 0x4b53_6204;

#[optimize(size)]
fn boxed_symbol(vm: &Vm, value: Value) -> Option<SymbolId> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.shape != ShapeId::DICT
        || header.aux_u32 != BOX_TAG_SYMBOL
    {
        return None;
    }
    vm.heap.get_inline(id, 0).and_then(Value::as_symbol)
}

#[optimize(size)]
fn symbol_this(vm: &Vm, this: Value) -> R<SymbolId> {
    if let Some(symbol) = this.as_symbol() {
        return Ok(symbol);
    }
    boxed_symbol(vm, this)
        .ok_or_else(|| err(ErrorKind::TypeError, "Symbol method called on non-symbol"))
}

#[optimize(size)]
fn symbol_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if super::number::is_construct_call(vm, this, symbol_ctor) {
        return Err(err(ErrorKind::TypeError, "Symbol is not a constructor"));
    }
    let description = if arg(args, 0).is_undefined() {
        None
    } else {
        Some(to_str(vm, host, arg(args, 0))?)
    };
    Ok(Value::from_symbol(vm.heap.alloc_symbol(description, false)))
}

#[optimize(size)]
fn symbol_for(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let key_id = to_str(vm, host, arg(args, 0))?;
        let key_value = Value::from_string(key_id);
        vm.root_temp(key_value);
        let atom = crate::vm::ops::string_to_atom(vm, key_id);
        let registry = registry_object(vm);
        if let Some(entry) = own_entry(vm, registry, atom) {
            return Ok(entry.value);
        }
        let symbol = Value::from_symbol(vm.heap.alloc_symbol(Some(key_id), true));
        vm.root_temp(symbol);
        crate::vm::property::add_property(vm, registry, atom, PropertyFlags::DEFAULT, symbol)?;
        Ok(symbol)
    })
}

/// Looks up an already-registered string key in the global symbol registry without call setup.
/// Missing keys and non-string arguments return `Value::EMPTY` so `symbol_for` handles them.
#[inline(never)]
pub(crate) fn symbol_for_shortcut(vm: &mut Vm, argc: u8, first: Value) -> Value {
    if argc == 0 {
        return Value::EMPTY;
    }
    let Some(str_id) = first.as_string() else {
        return Value::EMPTY;
    };
    let Some(registry) = vm.symbol_registry else {
        return Value::EMPTY;
    };
    let Some(atom) = crate::vm::ops::find_string_atom(vm, str_id) else {
        return Value::EMPTY;
    };
    let header = vm.heap.header(registry);
    if header.shape == ShapeId::EMPTY {
        return Value::EMPTY;
    }
    if header.shape == ShapeId::DICT {
        return vm
            .heap
            .dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.get(atom))
            .map_or(Value::EMPTY, |entry| entry.value);
    }
    let slot = match crate::vm::probe_place(vm, header.shape, atom) {
        Some(cached) => cached,
        None => crate::vm::place(vm, header.shape, atom),
    };
    match slot {
        Some(slot) => crate::vm::property::read_own_slot(vm, registry, header, slot.offset),
        None => Value::EMPTY,
    }
}

#[optimize(size)]
fn symbol_key_for(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = arg(args, 0);
    let symbol = value.as_symbol().ok_or_else(|| {
        let text = crate::builtins::describe::value_text(vm, value);
        err(ErrorKind::TypeError, &format!("{text} is not a symbol"))
    })?;
    if !symbol.is_gc_managed() {
        return Ok(Value::UNDEFINED);
    }
    if !vm.heap.symbol(symbol).is_some_and(|data| data.registered) {
        return Ok(Value::UNDEFINED);
    }
    Ok(find_registry_key(vm, symbol).unwrap_or(Value::UNDEFINED))
}

/// Looks up or creates a global symbol in the realm's `Symbol.for` registry.
#[optimize(size)]
pub fn symbol_for_key(vm: &mut Vm, key: &str) -> SymbolId {
    let key_atom = vm.atoms.intern(&crate::names::from_text(key));
    let registry = registry_object(vm);
    let existing = own_entry(vm, registry, key_atom);
    if let Some(entry) = existing
        && let Some(sym) = entry.value.as_symbol()
    {
        return sym;
    }
    let desc = vm.heap.strings.intern_str(key);
    let sym = vm.heap.alloc_symbol(Some(desc), true);
    let value = Value::from_symbol(sym);
    if existing.is_none() {
        let _ = crate::vm::property::add_property(
            vm,
            registry,
            key_atom,
            PropertyFlags::DEFAULT,
            value,
        );
    } else {
        let _ = define_data(vm, registry, key_atom, value, PropertyFlags::DEFAULT);
    }
    sym
}

/// Returns the `Symbol.for` registry key for `symbol`, if registered.
#[optimize(size)]
pub fn key_for_symbol(vm: &mut Vm, symbol: SymbolId) -> Option<String> {
    let value = find_registry_key(vm, symbol)?;
    value.as_string().map(|id| vm.heap.strings.name_text(id))
}

#[optimize(size)]
pub(crate) fn descriptive_text(vm: &Vm, id: SymbolId) -> String {
    let description = if id.is_well_known() {
        well_known_name(id).map(str::to_owned)
    } else {
        vm.heap
            .symbol(id)
            .and_then(|data| data.description)
            .map(|desc| vm.heap.strings.to_rust_string_lossy(desc))
    };
    match description {
        Some(desc) => format!("Symbol({desc})"),
        None => "Symbol()".to_owned(),
    }
}

pub(crate) fn descriptive_string(vm: &mut Vm, id: SymbolId) -> R<Value> {
    if id.is_well_known() {
        let text = descriptive_text(vm, id);
        return Ok(sval(vm, &text));
    }
    let Some(desc) = vm.heap.symbol(id).and_then(|data| data.description) else {
        return Ok(sval(vm, "Symbol()"));
    };
    if vm.heap.strings.is_ascii(desc) {
        let description = vm.heap.strings.to_rust_string_lossy(desc);
        return Ok(sval(vm, &format!("Symbol({description})")));
    }
    let mut units = Vec::with_capacity(8 + vm.heap.strings.len(desc) as usize);
    units.extend("Symbol(".encode_utf16());
    units.extend(vm.heap.strings.code_units(desc));
    units.push(u16::from(b')'));
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
}

#[optimize(size)]
fn symbol_to_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let id = symbol_this(vm, this)?;
    descriptive_string(vm, id)
}

#[optimize(size)]
fn symbol_value_of(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(Value::from_symbol(symbol_this(vm, this)?))
}

#[optimize(size)]
fn symbol_description(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(description_value(vm, symbol_this(vm, this)?))
}

#[optimize(size)]
fn symbol_to_primitive(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let id = symbol_this(vm, this)?;
    Ok(Value::from_symbol(id))
}

/// Installs the `Symbol` constructor, well-known symbols, and prototype methods.
#[optimize(size)]
#[inline(never)]
pub fn install_symbol_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let current = if intrinsics.object_proto.is_some() {
        *intrinsics
    } else {
        vm.intrinsics
    };
    let Some(object_proto) = current.object_proto.or(vm.intrinsics.object_proto) else {
        return;
    };
    let proto = current.symbol_proto.or(vm.intrinsics.symbol_proto);
    let _ = with_roots(vm, |vm| -> R<()> {
        let mut host = crate::DefaultHost;
        let symbol_proto = proto.unwrap_or_else(|| super::alloc_proto(vm, Some(object_proto)));
        intrinsics.symbol_proto = Some(symbol_proto);
        vm.intrinsics.symbol_proto = Some(symbol_proto);
        let proto_value = Value::from_object(symbol_proto);
        vm.root_temp(proto_value);
        let symbol_value = ctor(vm, &mut host, "Symbol", symbol_ctor, Some(symbol_proto));
        let Some(symbol_id) = symbol_value.as_object() else {
            return Ok(());
        };
        let prototype_atom = crate::atom::Atom::PROTOTYPE;
        let _ = define_data(
            vm,
            symbol_id,
            prototype_atom,
            proto_value,
            PropertyFlags::NONE,
        );
        for (name, id, _) in WELL_KNOWN {
            let atom = vm.atoms.intern(name);
            let _ = define_data(
                vm,
                symbol_id,
                atom,
                Value::from_symbol(*id),
                PropertyFlags::NONE,
            );
        }
        let ctor_atom = crate::atom::Atom::CONSTRUCTOR;
        let _ = define_data(
            vm,
            symbol_proto,
            ctor_atom,
            symbol_value,
            PropertyFlags(WRITE_CONF),
        );
        let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
        let tag = sval(vm, "Symbol");
        let _ = define_data(vm, symbol_proto, tag_atom, tag, PropertyFlags(CONF_ONLY));
        add_method(vm, proto_value, "toString", symbol_to_string, 0);
        add_method(vm, proto_value, "valueOf", symbol_value_of, 0);
        let key = Atom::from_symbol(SYMBOL_TO_PRIMITIVE);
        let imp = MethodImpl::Direct(symbol_to_primitive);
        let to_primitive = define_method_native(vm, key, "[Symbol.toPrimitive]", imp, 1)
            .map_or(Value::UNDEFINED, Value::from_object);
        let _ = define_data(
            vm,
            symbol_proto,
            key,
            to_primitive,
            PropertyFlags::CONFIGURABLE,
        );
        add_accessor(
            vm,
            proto_value,
            "description",
            Some(symbol_description),
            None,
        );
        add_method(vm, symbol_value, "for", symbol_for, 1);
        add_method(vm, symbol_value, "keyFor", symbol_key_for, 1);
        // `normalize_native_metadata` treats every native named Symbol as
        // non-constructible; keep the spec's constructible Symbol constructor
        // (its construct path throws inside the function) out of that pass.
        if let Some(pos) = vm
            .native_objects
            .iter()
            .position(|value| value.as_object() == Some(symbol_id))
        {
            vm.native_objects.swap_remove(pos);
        }
        registry_object(vm);
        Ok(())
    });
}

const WRITE_CONF: u8 = PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0;
const CONF_ONLY: u8 = PropertyFlags::CONFIGURABLE.0;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use crate::DefaultHost;
    use crate::realm::Realm;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn symbol_text_and_registry_keep_lone_surrogates() {
        assert_eq!(
            eval(
                r#"var s = Symbol('\uD800').toString();
                   [s.length, s.charCodeAt(7), String(Symbol('\uD800')) === s].join('|')"#
            ),
            "9|55296|true"
        );
        assert_eq!(eval("Symbol('abc').toString()"), "Symbol(abc)");
        assert_eq!(
            eval(
                r#"var k = Symbol.keyFor(Symbol.for('\uD800'));
                   [k.length, k.charCodeAt(0)].join('|')"#
            ),
            "1|55296"
        );
    }

    #[test]
    fn key_for_symbol_keeps_lone_surrogates() {
        let mut realm = Realm::new().expect("realm");
        let mut host = DefaultHost;
        let value = realm
            .eval_value(r#"Symbol.for('\uD800')"#, &mut host)
            .expect("symbol");
        let symbol = value.as_symbol().expect("symbol");
        let key = key_for_symbol(&mut realm.vm, symbol).expect("key");
        assert_eq!(crate::names::to_units(&key), vec![0xD800]);
        let plain = realm
            .eval_value("Symbol.for('ab')", &mut host)
            .expect("symbol");
        let plain = plain.as_symbol().expect("symbol");
        assert_eq!(key_for_symbol(&mut realm.vm, plain).as_deref(), Some("ab"));
    }

    #[test]
    fn symbol_for_shortcut_handles_hits_bailouts_and_dict_mode() {
        let source = r#"(() => {
          const out = [];
          const s1 = Symbol.for("app.key");
          const s2 = Symbol.for("app.key");
          const dyn = Symbol.for("app." + "key");
          const extra = Symbol.for("app.key", 123);
          const detached = Symbol.for;
          const viaCall = Symbol.for.call(null, "app.key");
          const viaDetached = detached("app.key");
          out.push([
            s1 === s2, s1 === dyn, s1 === extra, s1 === viaCall, s1 === viaDetached,
            Symbol.keyFor(s1),
          ].join(","));

          const special = [
            "", "a", "0", "42", "__proto__", "toString", "constructor",
            "caf\u00e9", "\u03b1\u03b2", "\uD800",
          ];
          const okSpecial = special.every((k) => {
            const a = Symbol.for(k);
            const b = Symbol.for(k);
            const c = Symbol.for(k.slice(0));
            return a === b && a === c && Symbol.keyFor(a) === k;
          });
          out.push(String(okSpecial));

          const ropeSrc = "prefix_0123456789_" + "suffix_0123456789";
          const r1 = Symbol.for(ropeSrc);
          const r2 = Symbol.for("prefix_0123456789_" + "suffix_0123456789");
          const r3 = Symbol.for(("xx" + ropeSrc + "yy").slice(2, 2 + ropeSrc.length));
          out.push([r1 === r2, r1 === r3, Symbol.keyFor(r1) === ropeSrc].join(","));

          const u0 = Symbol.for();
          const u1 = Symbol.for(undefined);
          const u2 = Symbol.for("undefined");
          const n1 = Symbol.for(123);
          const n2 = Symbol.for("123");
          const log = [];
          const objKey = { toString() { log.push("toString"); return "fromObj"; } };
          const o1 = Symbol.for(objKey);
          const o2 = Symbol.for("fromObj");
          out.push([u0 === u1, u1 === u2, n1 === n2, o1 === o2, log.join("")].join(","));

          const errs = [];
          for (const fn of [
            () => Symbol.for(Symbol("x")),
            () => Symbol.for(Object.create(null)),
            () => new Symbol.for("app.key"),
          ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
          }
          out.push(errs.join(","));

          const many = [];
          for (let i = 0; i < 80; i++) many.push(Symbol.for("dict_key_" + i));
          let dictHits = 0;
          for (let i = 0; i < 80; i++) {
            if (Symbol.for("dict_key_" + i) === many[i]) dictHits++;
          }
          out.push(String(dictHits));

          const saved = Symbol.for;
          Symbol.for = () => "replaced";
          const rep = Symbol.for("app.key");
          const origHit = saved("app.key") === s1;
          Symbol.for = saved;
          out.push(rep + "," + origHit);

          return out.join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "true,true,true,true,true,app.key|true|true,true,true|\
             true,true,true,true,toString|TypeError,TypeError,TypeError|80|replaced,true",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            engine
                .eval_script("var baseSym = Symbol.for('app.key');")
                .expect("register");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let hits = engine
                .eval_script(
                    "(() => { let n = 0; \
                     for (let i = 0; i < 32; i++) { \
                       if (Symbol.for('app.key') === baseSym) n++; \
                       if (Symbol.for.call(null, 'app.key') === baseSym) n++; \
                     } return n; })()",
                )
                .expect("shortcut loop");
            assert_eq!(hits, "64");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }

    #[test]
    fn symbol_for_shortcut_survives_gc_and_atom_reclaim() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var keep = Symbol.for('keep.key'); \
                 for (let i = 0; i < 40; i++) Symbol.for('bulk_' + i); \
                 var bulk39 = Symbol.for('bulk_39'); 0;",
            )
            .expect("setup");
        engine
            .eval_script(
                "(() => { for (let i = 0; i < 200; i++) { \
                  const tmp = 'ephemeral_' + i; ({ [tmp]: i }); \
                } })()",
            )
            .expect("ephemeral");
        let mut host = DefaultHost;
        engine.realm_mut().vm.collect_garbage(&mut host);
        let _ = engine.realm_mut().vm.reclaim_atoms(0);
        let result = engine
            .eval_script(
                "(() => { \
                  const h1 = Symbol.for('keep.key') === keep; \
                  const h2 = Symbol.for('keep.' + 'key') === keep; \
                  const h3 = Symbol.for('bulk_39') === bulk39; \
                  const fresh = Symbol.for('never.seen'); \
                  return [h1, h2, h3, fresh !== keep, \
                    Symbol.keyFor(keep), Symbol.keyFor(fresh)].join('|'); \
                })()",
            )
            .expect("verify");
        assert_eq!(result, "true|true|true|true|keep.key|never.seen");
    }
}
