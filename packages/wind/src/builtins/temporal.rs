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
mod dispatch;
pub(crate) mod state;
pub mod zoned;

use alloc::format;
use alloc::string::String;

use crate::atom::Atom;
use crate::builtins::error::stack::is_error_header;
use crate::builtins::meta::{MethodImpl, define_method_native, set_flags};
use crate::builtins::object::{define_data, own_entry, set_function_meta};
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

// Header `aux_u32` base for Temporal instances, disjoint from other `0x4b53_*` tags.
// Keeps `payload` exclusive to Error stack traces so the two never collide on `Ordinary`.
const TEMPORAL_AUX_BASE: u32 = 0x4b53_7400;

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

fn proto_atom(vm: &mut Vm, name: &str) -> Atom {
    vm.atoms.intern(&format!("__ks_temporal_proto_{name}"))
}

fn store_proto(vm: &mut Vm, name: &str, id: ObjectId) {
    let atom = proto_atom(vm, name);
    vm.declare_hidden(atom, Value::from_object(id));
}

/// Looks up an installed prototype by constructor name.
pub(crate) fn intrinsic_proto(vm: &mut Vm, name: &str) -> R<ObjectId> {
    let atom = proto_atom(vm, name);
    vm.hidden_global(atom)
        .and_then(Value::as_object)
        .ok_or_else(|| err(ErrorKind::TypeError, "missing Temporal prototype"))
}

/// Creates a prototype, constructor, and `Temporal` property for one type.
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
    debug_assert!((TAG_DATE..=TAG_ZONED).contains(&tag));
    let mut header = vm.heap.header(id);
    header.aux_u32 = TEMPORAL_AUX_BASE + tag;
    vm.heap.set_header(id, &header);
}

/// Returns the temporal type tag stored in an object's header, if any.
pub(crate) fn value_tag(vm: &Vm, value: Value) -> Option<u32> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary {
        return None;
    }
    if is_error_header(&header) {
        return None;
    }
    let tag = header.aux_u32.checked_sub(TEMPORAL_AUX_BASE)?;
    (TAG_DATE..=TAG_ZONED).contains(&tag).then_some(tag)
}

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

/// Resolves the prototype a temporal constructor call builds its instance on. Only the
/// constructor itself, or the context wind passes for another new target, is accepted.
fn resolve_construct_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    func: NativeFnPtr,
    name: &str,
) -> R<ObjectId> {
    let not_new = || {
        err(
            ErrorKind::TypeError,
            &format!("Temporal.{name} requires 'new'"),
        )
    };
    let id = this.as_object().ok_or_else(not_new)?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return Err(not_new());
    }
    let matches = vm
        .natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| core::ptr::fn_addr_eq(native.func, func));
    if !matches {
        return Err(not_new());
    }
    let proto = get_property(vm, host, this, Atom::PROTOTYPE)?;
    proto
        .as_object()
        .or(vm.intrinsics.object_proto)
        .ok_or_else(|| err(ErrorKind::TypeError, "prototype missing"))
}

/// Creates a fresh Temporal instance for a constructor call with `new`.
/// Rejects plain calls so `.call` cannot overwrite headers on existing objects.
pub(crate) fn create_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    func: NativeFnPtr,
    name: &str,
    tag: u32,
    state: &str,
) -> R<Value> {
    let proto = resolve_construct_proto(vm, host, this, func, name)?;
    instantiate(vm, proto, tag, state)
}

/// Builds a temporal instance using the intrinsic prototype for `name`.
pub(crate) fn make_temporal(vm: &mut Vm, name: &str, tag: u32, state: &str) -> R<Value> {
    let proto = intrinsic_proto(vm, name)?;
    instantiate(vm, proto, tag, state)
}

/// Installs the full `Temporal` namespace.
#[inline(never)]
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
    use alloc::{format, vec};
    use alloc::string::String;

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

    fn eval_in(realm: &mut crate::realm::Realm, src: &str) -> String {
        let mut host = crate::DefaultHost;
        let value = realm.vm.eval_source(src, &mut host).expect(src);
        crate::builtins::to_text(&mut realm.vm, &mut host, value).expect("text")
    }

    #[test]
    fn temporal_constructor_call_rejects_error_headers() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let setup = "var errs = [];\
            for (let i = 0; i < 12; i++) errs.push(new Error('e' + i));\
            var stacks = errs.map(e => e.stack);\
            var threw = 0;\
            for (const e of errs) {\
                Object.setPrototypeOf(e, Object.create(Temporal.PlainDate.prototype));\
                try { Temporal.PlainDate.call(e, 2020, 1, 1); }\
                catch (x) { threw += x.name === 'TypeError' ? 1 : 0; }\
            }\
            threw + ':' + errs.every((e, i) => e.stack === stacks[i]);";
        assert_eq!(eval_in(&mut realm, setup), "12:true");
        realm.vm.collect_garbage(&mut crate::DefaultHost);
        let after = "var fresh = new Error('fresh');\
            errs.every((e, i) => e.stack === stacks[i]) + ':' + (fresh.stack.indexOf('fresh') > 0)";
        assert_eq!(eval_in(&mut realm, after), "true:true");
    }

    #[test]
    fn temporal_getters_reject_error_headers() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let src = "var errs = [];\
            for (let i = 0; i < 12; i++) errs.push(new Error('g' + i));\
            var names = [];\
            for (const e of errs) {\
                Object.setPrototypeOf(e, Object.create(Temporal.PlainDate.prototype));\
                try { Temporal.PlainDate.call(e, 2020, 1, 1); } catch (x) {}\
                try { e.year; names.push('value'); } catch (x) { names.push(x.name); }\
            }\
            names.join(',');";
        let expected = ["TypeError"; 12].join(",");
        assert_eq!(eval_in(&mut realm, src), expected);
    }

    #[test]
    fn temporal_subclass_and_new_target_construction() {
        let src = "var out = [];\
            class D extends Temporal.PlainDate {}; out.push(new D(2020, 1, 1).year);\
            class T extends Temporal.PlainTime {\
            constructor(...a) { super(...a); } };\
            out.push(new T(12, 34).hour);\
            class DT extends Temporal.PlainDateTime {}; out.push(new DT(2020, 1, 2, 3, 4).day);\
            class YM extends Temporal.PlainYearMonth {}; out.push(new YM(2020, 5).month);\
            class MD extends Temporal.PlainMonthDay {}; out.push(new MD(5, 6).day);\
            class Du extends Temporal.Duration {}; out.push(new Du(1, 2).months);\
            class I extends Temporal.Instant {}; out.push(new I(0n).epochMilliseconds);\
            class Z extends Temporal.ZonedDateTime {}; out.push(new Z(0n, 'UTC').timeZoneId);\
            out.push(Reflect.construct(Temporal.PlainDate, [2020, 1, 3],\
                class extends Temporal.PlainDate {}).day);\
            out.push(new Temporal.PlainDate(2020, 1, 4).day);\
            out.join(',');";
        assert_eq!(eval(src), "2020,12,2,5,6,2,0,UTC,3,4");
    }

    #[test]
    fn temporal_prototypes_are_hidden_from_page() {
        let delete_control = "delete globalThis.__ks_temporal_proto_PlainDate_control; \
            try { Temporal.PlainDate.from('2020-01-02').year } \
            catch (e) { 'threw:' + e.message }";
        assert_eq!(eval(delete_control), "2020");
        let replace_control = "globalThis.__ks_temporal_proto_PlainDate_control = { fake: 1 }; \
            String(Temporal.PlainDate.from('2020-01-02').fake)";
        assert_eq!(eval(replace_control), "undefined");
        assert_eq!(
            eval("typeof globalThis.__ks_temporal_proto_PlainDate"),
            "undefined"
        );
        let delete_proto = "delete globalThis.__ks_temporal_proto_PlainDate; \
            try { Temporal.PlainDate.from('2020-01-02').year } \
            catch (e) { 'threw:' + e.message }";
        assert_eq!(eval(delete_proto), "2020");
        let replace_proto = "globalThis.__ks_temporal_proto_PlainDate = { fake: 1 }; \
            String(Temporal.PlainDate.from('2020-01-02').fake)";
        assert_eq!(eval(replace_proto), "undefined");
    }

    #[test]
    fn page_lexical_declarations_do_not_replace_temporal_prototypes() {
        for declaration in ["let", "const"] {
            let mut engine = crate::Engine::new().expect("engine");
            engine
                .eval_script(&format!(
                    "{declaration} __ks_temporal_proto_PlainDate = {{ fake: 1 }}; 0"
                ))
                .unwrap_or_else(|error| panic!("{declaration}: {error}"));
            let year = engine
                .eval_script("Temporal.PlainDate.from('2020-01-02').year")
                .unwrap_or_else(|error| panic!("{declaration} year: {error}"));
            assert_eq!(year, "2020", "{declaration}");
            let fake = engine
                .eval_script("String(Temporal.PlainDate.from('2020-01-02').fake)")
                .unwrap_or_else(|error| panic!("{declaration} fake: {error}"));
            assert_eq!(fake, "undefined", "{declaration}");
        }
    }

    fn live_traces(engine: &mut crate::Engine) -> usize {
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine.realm().vm.heap.stack_traces.live_len()
    }

    #[test]
    fn errors_in_low_trace_slots_are_not_temporal_objects() {
        let mut engine = crate::Engine::new().expect("engine");
        let source = r#"
            var errs;
            (function() {
                errs = [];
                for (var i = 0; i < 8; i++) {
                    var e = new Error("e" + i);
                    e.year = 2025; e.month = 3; e.day = 15;
                    e.hour = 4; e.minute = 5; e.second = 6;
                    e.days = 2;
                    e.toString = function() { return "1970-01-01T00:00:00Z"; };
                    errs.push(e);
                }
            })();
            (function() {
                var out = [];
                for (var i = 0; i < errs.length; i++) {
                    var x = errs[i];
                    out.push(new Temporal.PlainDate(2020, 1, 1).with(x).toString());
                    out.push(Temporal.PlainDate.from(x).toString());
                    out.push(Temporal.PlainTime.from(x).toString());
                    out.push(Temporal.PlainDateTime.from(x).toString());
                    out.push(Temporal.PlainYearMonth.from(x).toString());
                    out.push(Temporal.PlainMonthDay.from(x).toString());
                    out.push(String(Temporal.Duration.from(x).days));
                    out.push(String(Temporal.Instant.from(x).epochMilliseconds));
                    x.timeZone = "UTC";
                    out.push(Temporal.ZonedDateTime.from(x).timeZoneId);
                }
                return out.join(",");
            })()
        "#;
        let one = "2025-03-15,2025-03-15,04:05:06,2025-03-15T04:05:06,2025-03,03-15,2,0,UTC";
        assert_eq!(
            engine.eval_script(source).expect("low slots"),
            [one; 8].join(",")
        );
        assert_eq!(engine.eval_script("errs = null; 0").expect("drop"), "0");
        let _ = live_traces(&mut engine);
        let reused = r#"
            var errs;
            (function() {
                errs = [];
                for (var i = 0; i < 8; i++) {
                    var e = new Error("n" + i);
                    e.year = 2025; e.month = 3; e.day = 15;
                    e.toString = function() { return "1970-01-01T00:00:00Z"; };
                    errs.push(e);
                }
            })();
            (function() {
                var out = [];
                for (var i = 0; i < errs.length; i++) {
                    var x = errs[i];
                    out.push(new Temporal.PlainDate(2020, 1, 1).with(x).toString());
                    out.push(Temporal.PlainDate.from(x).toString());
                }
                return out.join(",");
            })()
        "#;
        assert_eq!(
            engine.eval_script(reused).expect("reused slots"),
            vec!["2025-03-15"; 16].join(",")
        );
        let iterator = r#"
            (function() {
                var it = "ab".matchAll(/a/g);
                it.year = 2025;
                return new Temporal.PlainDate(2020, 1, 1).with(it).toString();
            })()
        "#;
        assert_eq!(
            engine.eval_script(iterator).expect("iterator"),
            "2025-01-01"
        );
    }

    #[test]
    fn temporal_call_cannot_overwrite_error_trace_slots() {
        let mut engine = crate::Engine::new().expect("engine");
        let before = live_traces(&mut engine);
        let setup = r#"
            var victim1 = new Error("secret1");
            victim1.stack = "kept-override";
            var victim2 = new Error("secret2");
            var pad = [];
            for (var i = 0; i < 6; i++) pad.push(new Error("pad" + i));
            "ok"
        "#;
        assert_eq!(engine.eval_script(setup).expect("setup"), "ok");
        assert_eq!(
            engine
                .eval_script("Object.setPrototypeOf(victim2, Temporal.PlainDate.prototype); 0")
                .expect("proto"),
            "0"
        );
        let error = engine
            .eval_script("Temporal.PlainDate.call(victim2, 2020, 1, 1)")
            .expect_err("call");
        assert_eq!(error.kind, ErrorKind::TypeError);
        assert_eq!(
            engine
                .eval_script(
                    "Object.setPrototypeOf(victim2, Error.prototype); \
                     victim2.stack.startsWith('Error: secret2')"
                )
                .expect("victim2"),
            "true"
        );
        let attached = r#"
            var att1 = Reflect.construct(Error, ["att1"], Temporal.PlainDate);
            var att2 = new Error("att2");
            Object.setPrototypeOf(att2, Temporal.PlainDate.prototype);
            "ok"
        "#;
        assert_eq!(engine.eval_script(attached).expect("attached"), "ok");
        for source in [
            "Temporal.PlainDate.call(att1, 2020, 1, 1)",
            "Temporal.PlainTime.call(att1, 1, 2, 3)",
            "Temporal.PlainDate.call(att2, 2020, 1, 1)",
            "Reflect.get(Temporal.PlainDate.prototype, 'year', att1)",
        ] {
            let error = engine.eval_script(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError);
        }
        assert_eq!(
            engine.eval_script("victim1.stack").expect("victim1"),
            "kept-override"
        );
        assert_eq!(
            engine
                .eval_script("att1.stack.startsWith('Error: att1')")
                .expect("att1"),
            "true"
        );
        assert_eq!(
            engine
                .eval_script("att2.stack.startsWith('Error: att2')")
                .expect("att2"),
            "true"
        );
        assert_eq!(
            engine
                .eval_script("att1 = null; att2 = null; pad = null; 0")
                .expect("drop"),
            "0"
        );
        let _ = live_traces(&mut engine);
        assert_eq!(
            engine
                .eval_script(
                    "var fresh = new Error('fresh'); \
                     fresh.stack.startsWith('Error: fresh')"
                )
                .expect("fresh"),
            "true"
        );
        let _ = live_traces(&mut engine);
        assert_eq!(
            engine.eval_script("victim1.stack").expect("victim1"),
            "kept-override"
        );
        assert_eq!(
            engine
                .eval_script("victim2.stack.startsWith('Error: secret2')")
                .expect("victim2"),
            "true"
        );
        assert_eq!(
            engine
                .eval_script("victim1 = null; victim2 = null; fresh = null; 0")
                .expect("cleanup"),
            "0"
        );
        assert_eq!(live_traces(&mut engine), before);
    }

    #[test]
    fn stack_trace_limit_undefined_and_capture_preserve_temporal_tags() {
        let mut engine = crate::Engine::new().expect("engine");
        let before = live_traces(&mut engine);
        let setup = r#"
            Error.stackTraceLimit = undefined;
            var e = Reflect.construct(Error, ["x"], Temporal.PlainDateTime);
            "ok"
        "#;
        assert_eq!(engine.eval_script(setup).expect("setup"), "ok");
        let error = engine
            .eval_script("Temporal.PlainDateTime.call(e, 2020, 1, 2, 12, 34, 56)")
            .expect_err("call");
        assert_eq!(error.kind, ErrorKind::TypeError);
        assert_eq!(
            engine
                .eval_script("e.stack = 'override'; e.stack")
                .expect("override"),
            "override"
        );
        for source in [
            "Reflect.get(Temporal.PlainDateTime.prototype, 'year', e)",
            "Reflect.get(Temporal.PlainDate.prototype, 'year', e)",
        ] {
            let error = engine.eval_script(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError);
        }
        let dt_accessor = r#"
            var dt = new Temporal.PlainDateTime(2024, 6, 15, 10, 20, 30);
            Object.defineProperty(dt, "stack", Object.getOwnPropertyDescriptor(e, "stack"));
            dt.stack = "dt-override";
            [dt.stack, dt.toString()].join("|")
        "#;
        assert_eq!(
            engine.eval_script(dt_accessor).expect("dt accessor"),
            "dt-override|2024-06-15T10:20:30"
        );
        assert_eq!(
            engine.eval_script("e = null; dt = null; 0").expect("drop"),
            "0"
        );
        assert_eq!(live_traces(&mut engine), before);
        let dt_capture = r#"
            var e2 = Reflect.construct(Error, ["x"], Temporal.PlainDateTime);
            var dt2 = new Temporal.PlainDateTime(2024, 6, 15, 10, 20, 30);
            Error.captureStackTrace(dt2);
            dt2.stack = "dt2-override";
            [dt2.stack, dt2.toString()].join("|")
        "#;
        assert_eq!(
            engine.eval_script(dt_capture).expect("dt capture"),
            "dt2-override|2024-06-15T10:20:30"
        );
        let restored = r#"
            Error.stackTraceLimit = 10;
            Error.captureStackTrace(e2);
            e2.stack.startsWith("Error")
        "#;
        assert_eq!(engine.eval_script(restored).expect("restored"), "true");
        let error = engine
            .eval_script("Reflect.get(Temporal.PlainDate.prototype, 'year', e2)")
            .expect_err("still not temporal");
        assert_eq!(error.kind, ErrorKind::TypeError);
        let d = r#"
            var d = new Temporal.PlainDate(2024, 6, 15);
            Error.captureStackTrace(d);
            [d.toString(), typeof d.stack].join("|")
        "#;
        assert_eq!(engine.eval_script(d).expect("d"), "2024-06-15|string");
        assert_eq!(
            engine
                .eval_script("d.stack = 'custom'; [d.stack, d.toString()].join('|')")
                .expect("custom"),
            "custom|2024-06-15"
        );
        assert_eq!(
            engine
                .eval_script("Error.captureStackTrace(d); d.toString()")
                .expect("recapture"),
            "2024-06-15"
        );
    }

    #[test]
    fn temporal_subclassing_and_reflect_construct_work() {
        let subclass = r#"
            class SubDate extends Temporal.PlainDate {
                constructor(y, m, d) {
                    super(y, m, d);
                    this.tag = 'sub';
                }
            }
            const s = new SubDate(2025, 4, 5);
            [s instanceof SubDate, s instanceof Temporal.PlainDate, s.toString(), s.tag].join("|")
        "#;
        assert_eq!(eval(subclass), "true|true|2025-04-05|sub");
        let reflect = r#"
            function Custom() {}
            Custom.prototype = Object.create(Temporal.PlainTime.prototype);
            const r = Reflect.construct(Temporal.PlainTime, [9, 8, 7], Custom);
            [Object.getPrototypeOf(r) === Custom.prototype, r.toString()].join("|")
        "#;
        assert_eq!(eval(reflect), "true|09:08:07");
        assert_eq!(
            eval_err(
                "Temporal.PlainDate.call(Object.create(Temporal.PlainDate.prototype), 2020, 1, 1)"
            ),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("Temporal.PlainDate.call(Temporal.PlainTime, 2020, 1, 1)"),
            ErrorKind::TypeError
        );
    }
}
