// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Symbol` builtins, well-known symbols, and the global symbol registry.

use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{Vm, get_property, has_property, set_property};

use super::object::{add_accessor, add_method, define_data, own_entry, own_keys, set_function_meta};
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

const REGISTRY_KEY: &str = "\u{0}ks_symbol_registry";

fn registry_object(vm: &mut Vm) -> Option<ObjectId> {
    let atom = vm.atoms.intern(REGISTRY_KEY);
    if let Some(binding) = vm.global_binding(atom)
        && let Some(id) = binding.value.as_object()
    {
        return Some(id);
    }
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        None,
    );
    vm.declare_hidden(atom, Value::from_object(id));
    Some(id)
}

fn well_known_name(id: SymbolId) -> Option<&'static str> {
    WELL_KNOWN
        .iter()
        .find(|(_, symbol, _)| *symbol == id)
        .map(|(_, _, name)| *name)
}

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

// Mirrors the boxed-wrapper tag used by `number::make_symbol_wrapper`.
const BOX_TAG_SYMBOL: u32 = 0x4b53_6204;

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

fn symbol_this(vm: &Vm, this: Value) -> R<SymbolId> {
    if let Some(symbol) = this.as_symbol() {
        return Ok(symbol);
    }
    boxed_symbol(vm, this)
        .ok_or_else(|| err(ErrorKind::TypeError, "Symbol method called on non-symbol"))
}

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

fn symbol_for(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let key_id = to_str(vm, host, arg(args, 0))?;
        let key_value = Value::from_string(key_id);
        vm.root_temp(key_value);
        let atom = crate::vm::ops::string_to_atom(vm, key_id);
        let registry = registry_object(vm)
            .ok_or_else(|| err(ErrorKind::InternalError, "missing symbol registry"))?;
        let registry_value = Value::from_object(registry);
        vm.root_temp(registry_value);
        if has_property(vm, host, registry_value, atom)? {
            return get_property(vm, host, registry_value, atom);
        }
        let symbol = Value::from_symbol(vm.heap.alloc_symbol(Some(key_id), true));
        vm.root_temp(symbol);
        set_property(vm, host, registry_value, atom, symbol, false)?;
        Ok(symbol)
    })
}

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
    let registered = vm.heap.symbol(symbol).is_some_and(|data| data.registered);
    if !registered {
        return Ok(Value::UNDEFINED);
    }
    let Some(registry) = registry_object(vm) else {
        return Ok(Value::UNDEFINED);
    };
    for key in own_keys(vm, registry) {
        let atom = match key {
            super::object::KeyKind::Atom(atom) => atom,
            super::object::KeyKind::Index(index) => vm.atoms.intern(&index.to_string()),
        };
        let Some(entry) = own_entry(vm, registry, atom) else {
            continue;
        };
        if entry.value.as_symbol() == Some(symbol) {
            return Ok(super::object::key_value(vm, key));
        }
    }
    Ok(Value::UNDEFINED)
}

/// Looks up or creates a global symbol in the realm's `Symbol.for` registry.
pub fn symbol_for_key(vm: &mut Vm, key: &str) -> SymbolId {
    let key_atom = vm.atoms.intern(&crate::names::from_text(key));
    let Some(registry) = registry_object(vm) else {
        let desc = vm.heap.strings.intern_str(key);
        return vm.heap.alloc_symbol(Some(desc), true);
    };
    if let Some(entry) = own_entry(vm, registry, key_atom)
        && let Some(sym) = entry.value.as_symbol()
    {
        return sym;
    }
    let desc = vm.heap.strings.intern_str(key);
    let sym = vm.heap.alloc_symbol(Some(desc), true);
    let _ = define_data(
        vm,
        registry,
        key_atom,
        Value::from_symbol(sym),
        PropertyFlags::DEFAULT,
    );
    sym
}

/// Returns the `Symbol.for` registry key for `symbol`, if registered.
pub fn key_for_symbol(vm: &mut Vm, symbol: SymbolId) -> Option<String> {
    let registry = registry_object(vm)?;
    for key in own_keys(vm, registry) {
        let atom = match key {
            super::object::KeyKind::Atom(atom) => atom,
            super::object::KeyKind::Index(index) => vm.atoms.intern(&index.to_string()),
        };
        if own_entry(vm, registry, atom).and_then(|e| e.value.as_symbol()) == Some(symbol) {
            let val = super::object::key_value(vm, key);
            return val.as_string().map(|id| vm.heap.strings.name_text(id));
        }
    }
    None
}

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

fn symbol_to_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let id = symbol_this(vm, this)?;
    descriptive_string(vm, id)
}

fn symbol_value_of(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(Value::from_symbol(symbol_this(vm, this)?))
}

fn symbol_description(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(description_value(vm, symbol_this(vm, this)?))
}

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
        set_function_meta(vm, symbol_value, "Symbol", 0);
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
        let to_primitive_atom = Atom::from_symbol(SYMBOL_TO_PRIMITIVE);
        let to_primitive = vm.register_native(to_primitive_atom, symbol_to_primitive);
        set_function_meta(vm, to_primitive, "[Symbol.toPrimitive]", 1);
        let _ = define_data(
            vm,
            symbol_proto,
            to_primitive_atom,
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
}
