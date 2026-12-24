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

use super::meta::{MethodImpl, define_method_native, link_builtin_ctor};
use super::object::{add_accessor, add_method, define_data, own_entry, own_keys};
use super::{R, arg, ctor, err, fresh_object, sval, to_str, with_roots};

// Well-known symbols: id constant, property key, and display name.
macro_rules! well_known_symbols {
    ($(($const:ident, $id:expr, $key:literal, $name:literal)),* $(,)?) => {
        $(pub(crate) const $const: SymbolId = SymbolId($id);)*
        const WELL_KNOWN: &[(&str, SymbolId, &str)] = &[$(($key, $const, $name)),*];
    };
}

#[rustfmt::skip]
well_known_symbols!(
    (SYMBOL_ITERATOR, 0, "iterator", "Symbol.iterator"),
    (SYMBOL_ASYNC_ITERATOR, 1, "asyncIterator", "Symbol.asyncIterator"),
    (SYMBOL_TO_STRING_TAG, 2, "toStringTag", "Symbol.toStringTag"),
    (SYMBOL_TO_PRIMITIVE, 3, "toPrimitive", "Symbol.toPrimitive"),
    (SYMBOL_HAS_INSTANCE, 4, "hasInstance", "Symbol.hasInstance"),
    (SYMBOL_IS_CONCAT_SPREADABLE, 5, "isConcatSpreadable", "Symbol.isConcatSpreadable"),
    (SYMBOL_SPECIES, 6, "species", "Symbol.species"),
    (SYMBOL_MATCH, 7, "match", "Symbol.match"),
    (SYMBOL_MATCH_ALL, 8, "matchAll", "Symbol.matchAll"),
    (SYMBOL_REPLACE, 9, "replace", "Symbol.replace"),
    (SYMBOL_SEARCH, 10, "search", "Symbol.search"),
    (SYMBOL_SPLIT, 11, "split", "Symbol.split"),
    (SYMBOL_UNSCOPABLES, 12, "unscopables", "Symbol.unscopables"),
    (SYMBOL_DISPOSE, 13, "dispose", "Symbol.dispose"),
    (SYMBOL_ASYNC_DISPOSE, 14, "asyncDispose", "Symbol.asyncDispose"),
);

const REGISTRY_KEY: &str = "\u{0}ks_symbol_registry";

#[optimize(size)]
fn registry_object(vm: &mut Vm) -> ObjectId {
    let atom = vm.atoms.intern(REGISTRY_KEY);
    if let Some(binding) = vm.global_binding(atom)
        && let Some(id) = binding.value.as_object()
    {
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
    id
}

#[optimize(size)]
fn well_known_name(id: SymbolId) -> Option<&'static str> {
    WELL_KNOWN
        .iter()
        .find(|(_, symbol, _)| *symbol == id)
        .map(|(_, _, name)| *name)
}

/// Finds the key under which `symbol` is stored in the global symbol registry.
#[optimize(size)]
fn find_registry_key(vm: &mut Vm, symbol: SymbolId) -> Option<Value> {
    let registry = registry_object(vm);
    for key in own_keys(vm, registry) {
        let atom = super::object::key_atom(vm, key);
        if let Some(entry) = own_entry(vm, registry, atom)
            && entry.value.as_symbol() == Some(symbol)
        {
            return Some(super::object::key_value(vm, key));
        }
    }
    None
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
    description.map_or_else(|| "Symbol()".to_owned(), |desc| format!("Symbol({desc})"))
}

#[optimize(size)]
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
    let id = symbol_this(vm, this)?;
    if id.is_well_known() {
        return Ok(well_known_name(id).map_or(Value::UNDEFINED, |name| sval(vm, name)));
    }
    Ok(vm
        .heap
        .symbol(id)
        .and_then(|data| data.description)
        .map_or(Value::UNDEFINED, Value::from_string))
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
        link_builtin_ctor(vm, &mut host, symbol_proto, symbol_value, None, false);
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
