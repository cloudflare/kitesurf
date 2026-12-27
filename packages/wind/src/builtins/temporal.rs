// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Temporal` builtins backed by `temporal_rs`.

pub mod calendar;
pub mod convert;
pub mod duration;
pub mod error;
pub mod instant;
pub mod now;
pub mod options;
pub mod plain;
pub mod plain_date;
pub mod plain_date_time;
pub mod plain_month_day;
pub mod plain_time;
pub mod plain_year_month;
pub(crate) mod state;
pub mod zoned;

use crate::atom::Atom;
use crate::builtins::meta::{MethodImpl, define_method_native, set_flags};
use crate::builtins::object::{add_accessor, define_data, own_entry, set_function_meta};
use crate::builtins::{FLAG_NON_CONSTRUCTIBLE, R, err, fresh_object, sval};
use crate::error::ErrorKind;
use crate::heap::{FLAG_CTOR, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

pub(crate) const METHOD_FLAGS: PropertyFlags =
    PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

/// Internal slot tag for `Temporal.PlainDate`.
pub(crate) const TAG_DATE: u32 = 1;
/// Internal slot tag for `Temporal.PlainTime`.
pub(crate) const TAG_TIME: u32 = 2;
/// Internal slot tag for `Temporal.PlainDateTime`.
pub(crate) const TAG_DATETIME: u32 = 3;
/// Internal slot tag for `Temporal.PlainYearMonth`.
pub(crate) const TAG_YEAR_MONTH: u32 = 4;
/// Internal slot tag for `Temporal.PlainMonthDay`.
pub(crate) const TAG_MONTH_DAY: u32 = 5;
/// Internal slot tag for `Temporal.Duration`.
pub(crate) const TAG_DURATION: u32 = 6;
/// Internal slot tag for `Temporal.Instant`.
pub(crate) const TAG_INSTANT: u32 = 7;
/// Internal slot tag for `Temporal.ZonedDateTime`.
pub(crate) const TAG_ZONED: u32 = 8;

/// Internal symbol holding a temporal object's serialized state string.
const STATE_SYMBOL: SymbolId = SymbolId(0x4000_0001);

fn state_atom() -> Atom {
    Atom::from_symbol(STATE_SYMBOL)
}

/// Marks a native function value as non-constructible.
#[rustfmt::skip]
pub(crate) fn mark_non_ctor(vm: &mut Vm, value: Value) {
    set_flags(vm, value, FLAG_NON_CONSTRUCTIBLE);
}

/// Registers and defines a method with the given function length.
#[rustfmt::skip]
#[optimize(size)]
pub(crate) fn add_method_len(
    vm: &mut Vm,
    target: ObjectId,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) {
    let atom = vm.atoms.intern(name);
    let Some(native) =
        define_method_native(vm, atom, name, MethodImpl::Direct(func), length)
    else {
        return;
    };
    let _ = define_data(vm, target, atom, Value::from_object(native), METHOD_FLAGS);
}

/// Registers and defines a prototype getter accessor.
pub(crate) fn add_getter(vm: &mut Vm, target: ObjectId, name: &str, func: NativeFnPtr) {
    add_accessor(vm, Value::from_object(target), name, Some(func), None);
}

fn proto_atom(vm: &mut Vm, name: &str) -> Atom {
    vm.atoms.intern(&format!("__ks_temporal_proto_{name}"))
}

fn store_proto(vm: &mut Vm, name: &str, id: ObjectId) {
    let atom = proto_atom(vm, name);
    vm.declare_global(atom, Value::from_object(id), true);
}

/// Looks up an installed prototype by constructor name.
pub(crate) fn intrinsic_proto(vm: &mut Vm, name: &str) -> R<ObjectId> {
    let atom = proto_atom(vm, name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .and_then(Value::as_object)
        .ok_or_else(|| err(ErrorKind::TypeError, "missing Temporal prototype"))
}

/// Creates a prototype, constructor, and `Temporal` property for one type.
#[optimize(size)]
pub(crate) fn add_constructor(
    vm: &mut Vm,
    temporal: ObjectId,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) -> R<(ObjectId, ObjectId)> {
    let base = vm.enter_roots();
    let object_proto = vm.intrinsics.object_proto;
    let proto = crate::builtins::alloc_proto(vm, object_proto);
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    vm.root_temp(native);
    let result = init_constructor(vm, temporal, proto, native, name, length);
    vm.exit_roots(base);
    result
}

#[rustfmt::skip]
#[optimize(size)]
fn init_constructor(
    vm: &mut Vm,
    temporal: ObjectId,
    proto: ObjectId,
    native: Value,
    name: &str,
    length: u32,
) -> R<(ObjectId, ObjectId)> {
    let ctor_id = native
        .as_object()
        .ok_or_else(|| err(ErrorKind::InternalError, "constructor allocation failed"))?;
    set_flags(vm, native, FLAG_CTOR);
    let proto_value = Value::from_object(proto);
    let proto_atom = crate::atom::Atom::PROTOTYPE;
    let _ = define_data(vm, ctor_id, proto_atom, proto_value, PropertyFlags::NONE);
    set_function_meta(vm, native, name, length);
    let atom = vm.atoms.intern(name);
    let _ = define_data(vm, temporal, atom, native, METHOD_FLAGS);
    let ctor_atom = crate::atom::Atom::CONSTRUCTOR;
    let _ = define_data(vm, proto, ctor_atom, native, METHOD_FLAGS);
    store_proto(vm, name, proto);
    Ok((proto, ctor_id))
}

fn write_tag(vm: &mut Vm, id: ObjectId, tag: u32) {
    let mut header = vm.heap.header(id);
    header.payload = u64::from(tag);
    vm.heap.set_header(id, &header);
}

/// Returns the temporal type tag stored in an object's header, if any.
pub(crate) fn value_tag(vm: &Vm, value: Value) -> Option<u32> {
    let id = value.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Ordinary {
        return None;
    }
    let tag = vm.heap.header(id).payload as u32;
    (TAG_DATE..=TAG_ZONED).contains(&tag).then_some(tag)
}

#[optimize(size)]
fn instantiate(vm: &mut Vm, proto: ObjectId, tag: u32, state: &str) -> R<Value> {
    let base = vm.enter_roots();
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        Some(proto),
    );
    let value = Value::from_object(id);
    vm.root_temp(value);
    write_tag(vm, id, tag);
    let text = sval(vm, state);
    vm.root_temp(text);
    let _ = define_data(vm, id, state_atom(), text, PropertyFlags::NONE);
    vm.exit_roots(base);
    Ok(value)
}

/// Reads the serialized state string of a temporal instance with `tag`.
pub(crate) fn instance_state(vm: &Vm, value: Value, tag: u32) -> Option<String> {
    let id = value.as_object()?;
    if value_tag(vm, value) != Some(tag) {
        return None;
    }
    let entry = own_entry(vm, id, state_atom())?;
    let string = entry.value.as_string()?;
    Some(vm.heap.strings.to_rust_string_lossy(string))
}

#[optimize(size)]
fn proto_chain_has(vm: &Vm, start: ObjectId, target: ObjectId) -> bool {
    let mut current = Some(start);
    for _ in 0..64 {
        let Some(id) = current else {
            return false;
        };
        if id == target {
            return true;
        }
        current = vm.heap.proto_of(id);
    }
    false
}

/// Resolves the target instance for a temporal constructor call.
#[optimize(size)]
pub(crate) fn resolve_construct_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    func: NativeFnPtr,
    name: &str,
) -> R<ConstructTarget> {
    let Some(id) = this.as_object() else {
        return Err(err(
            ErrorKind::TypeError,
            &format!("Temporal.{name} requires 'new'"),
        ));
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::NativeFn {
        let matches = vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| core::ptr::fn_addr_eq(native.func, func));
        if !matches {
            return Err(err(
                ErrorKind::TypeError,
                &format!("Temporal.{name} requires 'new'"),
            ));
        }
        let proto_atom = crate::atom::Atom::PROTOTYPE;
        let proto = get_property(vm, host, this, proto_atom)?;
        let proto_id = proto
            .as_object()
            .or(vm.intrinsics.object_proto)
            .ok_or_else(|| err(ErrorKind::TypeError, "prototype missing"))?;
        return Ok(ConstructTarget::New(proto_id));
    }
    if header.kind == ObjectKind::Ordinary && value_tag(vm, this).is_none() {
        let target = intrinsic_proto(vm, name)?;
        if proto_chain_has(vm, id, target) {
            return Ok(ConstructTarget::Existing(id));
        }
    }
    Err(err(
        ErrorKind::TypeError,
        &format!("Temporal.{name} requires 'new'"),
    ))
}

/// Target object for a temporal constructor invocation.
pub(crate) enum ConstructTarget {
    /// Create a fresh object with this prototype.
    New(ObjectId),
    /// Populate an already allocated subclass instance.
    Existing(ObjectId),
}

/// Creates or fills the instance for a Temporal constructor call.
#[optimize(size)]
pub(crate) fn create_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    func: NativeFnPtr,
    name: &str,
    tag: u32,
    state: &str,
) -> R<Value> {
    match resolve_construct_target(vm, host, this, func, name)? {
        ConstructTarget::New(proto) => instantiate(vm, proto, tag, state),
        ConstructTarget::Existing(id) => {
            let value = Value::from_object(id);
            let base = vm.enter_roots();
            vm.root_temp(value);
            write_tag(vm, id, tag);
            let text = sval(vm, state);
            vm.root_temp(text);
            let _ = define_data(vm, id, state_atom(), text, PropertyFlags::NONE);
            vm.exit_roots(base);
            Ok(value)
        }
    }
}

/// Builds a temporal instance using the intrinsic prototype for `name`.
pub(crate) fn make_temporal(vm: &mut Vm, name: &str, tag: u32, state: &str) -> R<Value> {
    let proto = intrinsic_proto(vm, name)?;
    instantiate(vm, proto, tag, state)
}

/// Installs the full `Temporal` namespace.
#[inline(never)]
#[optimize(size)]
pub fn install_temporal_builtins(vm: &mut Vm) {
    let base = vm.enter_roots();
    let object_proto = vm.intrinsics.object_proto;
    let temporal = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        object_proto,
    );
    let value = Value::from_object(temporal);
    vm.root_temp(value);
    let tag_key = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag_val = sval(vm, "Temporal");
    vm.root_temp(tag_val);
    let _ = define_data(vm, temporal, tag_key, tag_val, PropertyFlags::CONFIGURABLE);
    let atom = vm.atoms.intern("Temporal");
    vm.declare_global(atom, value, true);
    plain::install_plain_temporal(vm, temporal);
    duration::install(vm, temporal);
    instant::install(vm, temporal);
    zoned::install_zoned(vm, temporal);
    now::install_now(vm, temporal);
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;

    fn eval(src: &str) -> String {
        crate::eval_fresh(src).unwrap_or_else(|error| panic!("{src}: {error}"))
    }

    fn eval_err(src: &str) -> ErrorKind {
        crate::eval_fresh(src).expect_err(src).kind
    }

    #[test]
    fn basic_temporal_surface() {
        assert_eq!(
            eval("new Temporal.PlainDate(2020, 2, 29).toString()"),
            "2020-02-29"
        );
        assert_eq!(eval("Temporal.PlainDate.from('2020-01-02').dayOfWeek"), "4");
        assert_eq!(
            eval("new Temporal.PlainTime(12, 34, 56, 789).toString()"),
            "12:34:56.789"
        );
        assert_eq!(eval("new Temporal.Duration(1, 2).toString()"), "P1Y2M");
        assert_eq!(eval("new Temporal.Instant(0n).epochMilliseconds"), "0");
        assert_eq!(
            eval("new Temporal.ZonedDateTime(0n, 'UTC').timeZoneId"),
            "UTC"
        );
        assert_eq!(
            eval_err("Temporal.PlainDate.prototype.year.call({})"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.PlainDate(2020, 1, 1)"),
            ErrorKind::TypeError
        );
    }

    #[test]
    fn plain_date_from_rejects_out_of_range_bc_era_year() {
        let source = "Temporal.PlainDate.from({calendar:\"gregory\", era:\"bc\", \
                      eraYear:-2147483648, month:1, day:1})";
        assert_eq!(eval_err(source), ErrorKind::RangeError);
    }
}
