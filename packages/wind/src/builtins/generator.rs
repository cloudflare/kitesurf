// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator helpers, generator suspension records, and async generator states.

mod helpers;
mod methods;
mod prelude;
pub(crate) mod slots;
#[cfg(test)]
mod async_tests;

use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_DYNAMIC_CTOR, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;

use super::{err, fresh_object, with_roots};

pub use crate::heap::GeneratorState;

pub(crate) const GENERATOR_PROTO_GLOBAL: &str = "__ksGeneratorProto";
const ITERATOR_CTOR_HIDDEN: &str = "\0ks_iterator_ctor";
const ITERATOR_PROTO_HIDDEN: &str = "\0ks_iterator_proto";

/// Records the intrinsic Iterator constructor and prototype for fallback lookups.
pub(crate) fn record_intrinsic_iterator(vm: &mut Vm, ctor: Value, proto: Value) {
    let ctor_atom = vm.atoms.intern(ITERATOR_CTOR_HIDDEN);
    vm.declare_hidden(ctor_atom, ctor);
    let proto_atom = vm.atoms.intern(ITERATOR_PROTO_HIDDEN);
    vm.declare_hidden(proto_atom, proto);
}

/// Returns the intrinsic Iterator prototype when `callee` is the Iterator constructor.
pub(crate) fn iterator_proto(
    vm: &mut Vm,
    callee: crate::value::ObjectId,
) -> Option<crate::value::ObjectId> {
    let ctor_atom = vm.atoms.intern(ITERATOR_CTOR_HIDDEN);
    let ctor = vm.global_binding(ctor_atom)?.value;
    if ctor.as_object() != Some(callee) {
        return None;
    }
    let proto_atom = vm.atoms.intern(ITERATOR_PROTO_HIDDEN);
    vm.global_binding(proto_atom)?.value.as_object()
}

/// Async generator suspension state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AsyncGeneratorState {
    #[default]
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

/// Outcome requested from the VM by a generator resume helper.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratorAction {
    Run,
    Done(Value),
    Raise(Value),
}

macro_rules! suspension_record {
    ($name:ident, $state:ident, $label:literal) => {
        #[derive(Clone, Debug, Default)]
        pub struct $name {
            pub state: $state,
            pub saved: Vec<Value>,
            pub awaiting: Option<Value>,
        }
        impl $name {
            pub fn new() -> Self {
                Self::default()
            }
            pub fn is_done(&self) -> bool {
                self.state == $state::Completed
            }
            pub fn next(&mut self, sent: Value) -> Result<GeneratorAction, JsError> {
                match self.state {
                    $state::Completed => Ok(GeneratorAction::Done(Value::UNDEFINED)),
                    $state::Executing => Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    )),
                    $state::SuspendedStart | $state::SuspendedYield => {
                        self.state = $state::Executing;
                        self.saved.push(sent);
                        Ok(GeneratorAction::Run)
                    }
                }
            }
            pub fn r#return(&mut self, value: Value) -> Result<GeneratorAction, JsError> {
                if self.state == $state::Executing {
                    return Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    ));
                }
                self.state = $state::Completed;
                Ok(GeneratorAction::Done(value))
            }
            pub fn throw(&mut self, error: Value) -> Result<GeneratorAction, JsError> {
                match self.state {
                    $state::Executing => Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    )),
                    $state::SuspendedStart | $state::Completed => {
                        self.state = $state::Completed;
                        Ok(GeneratorAction::Raise(error))
                    }
                    $state::SuspendedYield => {
                        self.state = $state::Executing;
                        self.saved.push(error);
                        Ok(GeneratorAction::Raise(error))
                    }
                }
            }
            pub fn yield_value(&mut self, value: Value) -> Result<Value, JsError> {
                if self.state != $state::Executing {
                    return Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is not executing"),
                    ));
                }
                self.state = $state::SuspendedYield;
                self.saved.push(value);
                Ok(value)
            }
            pub fn complete(&mut self, value: Value) -> GeneratorAction {
                self.state = $state::Completed;
                GeneratorAction::Done(value)
            }
        }
    };
}

suspension_record!(GeneratorRecord, GeneratorState, "Generator");
suspension_record!(AsyncGeneratorRecord, AsyncGeneratorState, "AsyncGenerator");

fn prelude_entry(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
    index: i32,
    name: &'static str,
) -> Value {
    let value = crate::vm::get_element(vm, host, result, Value::from_i32(index))
        .unwrap_or_else(|_| panic!("iterator prelude entry {name}"));
    vm.root_temp(value);
    value
}

fn native_set_function_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let func = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(source_id) = args.get(1).and_then(|value| value.as_string()) else {
        return Ok(Value::UNDEFINED);
    };
    let text = vm.heap.strings.to_rust_string_lossy(source_id);
    crate::builtins::function::set_function_source(vm, host, func, &text);
    Ok(Value::UNDEFINED)
}

fn native_mark_non_constructible(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(id) = args.first().and_then(|value| value.as_object()) {
        let mut header = vm.heap.header(id);
        header.flags =
            (header.flags & !crate::heap::FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(id, &header);
        let prototype_atom = vm.atoms.intern("prototype");
        if crate::builtins::object::own_entry(vm, id, prototype_atom).is_some() {
            crate::vm::property_cold::forget_own_property(vm, id, prototype_atom);
        }
    }
    Ok(Value::UNDEFINED)
}

fn mark_dynamic_ctor(vm: &mut Vm, value: Value) {
    if let Some(id) = value.as_object() {
        let mut header = vm.heap.header(id);
        header.flags |= FLAG_DYNAMIC_CTOR;
        vm.heap.set_header(id, &header);
    }
}

fn async_from_sync_create(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let iterator = args.first().copied().unwrap_or(Value::UNDEFINED);
        let next = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        vm.root_temp(iterator);
        vm.root_temp(next);
        let proto = crate::builtins::object::get_global(vm, "__ks_async_from_sync_proto")
            .and_then(|value| value.as_object())
            .ok_or_else(|| err(ErrorKind::InternalError, "async from sync proto missing"))?;
        let wrapper = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            Some(proto),
        );
        let value = Value::from_object(wrapper);
        vm.root_temp(value);
        let record = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let record_value = Value::from_object(record);
        vm.root_temp(record_value);
        for (name, field) in [
            ("iterator", iterator),
            ("next", next),
            ("done", Value::FALSE),
        ] {
            let atom = vm.atoms.intern(name);
            let _ = crate::builtins::object::define_data(
                vm,
                record,
                atom,
                field,
                PropertyFlags::DEFAULT,
            )?;
        }
        slots::write_slot(vm, wrapper, 2, record_value)?;
        Ok(value)
    })
}

pub(crate) fn capture_iterator_helpers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<(), JsError> {
    helpers::capture_helpers(vm, host)
}

/// Installs `Iterator`, `Iterator.from`, and ES2025 iterator helpers.
pub fn install_iterator_builtins(vm: &mut Vm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    let mark_atom = vm.atoms.intern("__ks_mark_non_constructible");
    let mark_fn = vm.register_native(mark_atom, native_mark_non_constructible);
    vm.declare_global(mark_atom, mark_fn, true);
    let slot_get_atom = vm.atoms.intern("__ks_slot_get");
    let slot_get_fn = vm.register_native(slot_get_atom, slots::native_slot_get);
    vm.declare_global(slot_get_atom, slot_get_fn, true);
    let slot_set_atom = vm.atoms.intern("__ks_slot_set");
    let slot_set_fn = vm.register_native(slot_set_atom, slots::native_slot_set);
    vm.declare_global(slot_set_atom, slot_set_fn, true);
    let source_atom = vm.atoms.intern("__ks_set_function_source");
    let source_fn = vm.register_native(source_atom, native_set_function_source);
    vm.declare_global(source_atom, source_fn, true);
    let build_atom = vm.atoms.intern("__ks_build_dynamic_generator_function");
    let build_fn = vm.register_native(build_atom, helpers::native_build_dynamic_generator_function);
    vm.declare_global(build_atom, build_fn, true);
    let proposals_atom = vm.atoms.intern("__ks_proposals");
    let proposals = if vm.proposals {
        Value::TRUE
    } else {
        Value::FALSE
    };
    vm.declare_global(proposals_atom, proposals, true);
    let result = vm
        .eval_source(prelude::ITERATOR_PRELUDE, &mut host)
        .expect("iterator prelude compiles");
    vm.remove_global(proposals_atom);
    vm.remove_global(mark_atom);
    vm.remove_global(slot_get_atom);
    vm.remove_global(slot_set_atom);
    vm.root_temp(result);
    let iterator = prelude_entry(vm, &mut host, result, 0, "Iterator");
    let proto = prelude_entry(vm, &mut host, result, 1, "iterator proto");
    let generator_proto = prelude_entry(vm, &mut host, result, 2, "generator proto");
    let async_gen_proto = prelude_entry(vm, &mut host, result, 3, "async generator proto");
    let constructor_atom = vm.atoms.intern("constructor");
    let generator_func_proto =
        crate::vm::get_property(vm, &mut host, generator_proto, constructor_atom)
            .expect("generator function prototype");
    vm.root_temp(generator_func_proto);
    let async_gen_func_proto =
        crate::vm::get_property(vm, &mut host, async_gen_proto, constructor_atom)
            .expect("async generator function prototype");
    vm.root_temp(async_gen_func_proto);
    let async_func_proto = crate::builtins::object::get_global(vm, "__ks_async_func_proto")
        .expect("async function prototype");
    vm.root_temp(async_func_proto);
    for proto in [generator_func_proto, async_gen_func_proto, async_func_proto] {
        let ctor = crate::vm::get_property(vm, &mut host, proto, constructor_atom)
            .expect("dynamic function constructor");
        mark_dynamic_ctor(vm, ctor);
    }
    let async_from_sync_proto = prelude_entry(vm, &mut host, result, 4, "async from sync proto");
    let _async_gen_ctor = prelude_entry(vm, &mut host, result, 5, "AsyncGeneratorFunction");
    let try_get = prelude_entry(vm, &mut host, result, 6, "try get helper");
    let meta_fn = prelude_entry(vm, &mut host, result, 7, "meta helper");
    let current_record = prelude_entry(vm, &mut host, result, 8, "current record");
    let shared = prelude_entry(vm, &mut host, result, 9, "values shared with the methods");
    let create_atom = vm.atoms.intern("\0ks_async_from_sync_create");
    let create_fn = vm.register_native(create_atom, async_from_sync_create);
    vm.root_temp(create_fn);
    let iterator_atom = vm.atoms.intern("Iterator");
    vm.declare_global(iterator_atom, iterator, true);
    let hidden = [
        (GENERATOR_PROTO_GLOBAL, generator_proto),
        ("__ks_async_gen_proto", async_gen_proto),
        ("__ks_generator_func_proto", generator_func_proto),
        ("__ks_async_gen_func_proto", async_gen_func_proto),
        ("__ks_async_func_proto", async_func_proto),
        ("__ks_async_from_sync_proto", async_from_sync_proto),
        ("\0ks_async_from_sync_create", create_fn),
        ("__ks_try_get", try_get),
        (helpers::SHARED_VALUES, shared),
        (helpers::CURRENT_RECORD, current_record),
    ];
    for (name, value) in hidden {
        let atom = vm.atoms.intern(name);
        if name.starts_with('\0') {
            vm.declare_hidden(atom, value);
        } else {
            vm.declare_global(atom, value, true);
        }
    }
    helpers::install_iterator_natives(vm, &mut host, iterator, proto, meta_fn)
        .expect("iterator native helpers");
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::R;
    use crate::realm::Realm;
    use crate::vm::ops;

    fn make_realm() -> Realm {
        let mut realm = Realm::with_proposals().expect("realm");
        let mut vm = std::mem::take(&mut realm.vm);
        vm.installing_builtins = true;
        install_iterator_builtins(&mut vm);
        vm.chunks.mark_builtins();
        vm.installing_builtins = false;
        realm.vm = vm;
        realm
    }

    #[test]
    fn get_prototype_of_reports_the_stored_prototype() {
        let source = r#"
            var functions = [function* () {}, async function* () {}, async function () {},
                             { *m() {} }.m, class { static async *m() {} }.m, function () {},
                             (function* () {}).constructor("yield 1")];
            var values = functions.concat(functions.map(function (f) { return f.prototype || f; }), [
                functions[0](), functions[1](), new Proxy(functions[0], {}),
                Object.setPrototypeOf(function* () {}, null)]);
            var agree = values.every(function (v) {
                return Object.getPrototypeOf(v) === Reflect.getPrototypeOf(v);
            });
            // A generator as `constructor` says nothing about the prototype of the object.
            var plain = [{ constructor: functions[0] }, { constructor: functions[1] }];
            [agree, Object.getPrototypeOf(functions[0]) === functions[0].constructor.prototype,
             plain.every(function (v) { return Object.getPrototypeOf(v) === Object.prototype; }),
             Object.getPrototypeOf.name, Object.getPrototypeOf.length,
             "prototype" in Object.getPrototypeOf].join()
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("prototypes"),
            "true,true,true,getPrototypeOf,1,false"
        );
    }

    fn eval_js(realm: &mut Realm, src: &str) -> R<String> {
        let mut host = crate::DefaultHost;
        let value = realm.vm.eval_source(src, &mut host)?;
        let text = ops::to_string_value_with_host(&mut realm.vm, &mut host, value)?;
        let id = text
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "no string"))?;
        Ok(realm.vm.heap.strings.to_rust_string_lossy(id))
    }

    #[test]
    fn iterator_helpers_transform_and_terminate_arrays() {
        let mut realm = make_realm();
        let src = r#"
            Iterator.from([1, 2, 3, 4])
              .filter(function(x) { return x % 2 === 0; })
              .map(function(x, i) { return x * 10 + i; })
              .take(1)
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("map"), "20");
        let pipeline = r#"
            Iterator.from([1, 2, 3, 4, 5])
              .drop(2)
              .take(2)
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, pipeline).expect("drop"), "3,4");
        let flat = r#"
            Iterator.from([1, 2])
              .flatMap(function(x) { return [x, x * 10]; })
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, flat).expect("flatMap"), "1,10,2,20");
        let reduce = r#"
            Iterator.from([1, 2, 3]).reduce(function(acc, x, i) {
              return acc + x * (i + 1);
            }, 0);
        "#;
        assert_eq!(eval_js(&mut realm, reduce).expect("reduce"), "14");
        let string_iter = r#"
            Iterator.from("abc").map(function(ch) { return ch + "!"; }).toArray().join("");
        "#;
        assert_eq!(eval_js(&mut realm, string_iter).expect("string"), "a!b!c!");
    }

    #[test]
    fn iterator_predicates_short_circuit_and_close_sources() {
        let mut realm = make_realm();
        let src = r#"
            var closed = false;
            var source = {
              i: 0,
              next: function() { this.i = this.i + 1; return { value: this.i, done: this.i > 5 }; },
              return: function() { closed = true; return { value: undefined, done: true }; }
            };
            var found = Iterator.from(source).find(function(x) { return x > 2; });
            [found, closed].join(",");
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("find"), "3,true");
        let checks = r#"
            var seen = [];
            var some = Iterator.from([1, 2, 3, 4]).some(function(x) {
              seen.push(x); return x === 2;
            });
            var every = Iterator.from([2, 4, 5, 6]).every(function(x) {
              return x % 2 === 0;
            });
            var forEachCount = 0;
            Iterator.from([1, 2, 3]).forEach(function(x, i) {
              forEachCount = forEachCount + x + i;
            });
            [some, seen.join(""), every, forEachCount].join(",");
        "#;
        assert_eq!(
            eval_js(&mut realm, checks).expect("checks"),
            "true,12,false,9"
        );
        let neg = r#"
            var bad = false;
            try { Iterator.from(42); } catch (e) { bad = e.name === "TypeError"; }
            bad;
        "#;
        assert_eq!(eval_js(&mut realm, neg).expect("neg"), "true");
    }

    #[test]
    fn iterator_join_rejects_symbols_and_closes() {
        let mut realm = make_realm();
        let src = r#"
            var closed = false;
            var steps = 0;
            var source = {
              [Symbol.iterator]: function() { return this; },
              next: function() { steps++; return steps === 1 ? {value: Symbol("x"), done: false} : {value: undefined, done: true}; },
              return: function() { closed = true; return {value: undefined, done: true}; }
            };
            var valueError = "";
            try { Iterator.from(source).join(","); } catch (e) { valueError = e.name; }
            var sepClosed = false;
            var sepSteps = 0;
            var sepSource = {
              [Symbol.iterator]: function() { return this; },
              next: function() { sepSteps++; return sepSteps === 1 ? {value: 1, done: false} : {value: undefined, done: true}; },
              return: function() { sepClosed = true; return {value: undefined, done: true}; }
            };
            var sepError = "";
            try { Iterator.from(sepSource).join(Symbol("s")); } catch (e) { sepError = e.name; }
            var log = [];
            var obj = {toString: function() { log.push("ts"); return "T"; }, valueOf: function() { log.push("vo"); return 1; }};
            var joined = Iterator.from([obj, 2]).join(",");
            [valueError, closed, sepError, sepClosed, joined, log.join(",")].join("|");
        "#;
        assert_eq!(
            eval_js(&mut realm, src).expect("join"),
            "TypeError|true|TypeError|true|T,2|ts"
        );
    }

    #[test]
    fn generators_start_suspended_and_inherit_iterator_helpers() {
        let mut realm = make_realm();
        let empty = r#"
            var ran = false;
            function* g() { ran = true; }
            var it = g();
            var ranBeforeNext = ran;
            var result = it.next();
            [
              ranBeforeNext === false,
              ran === true,
              result.value === undefined,
              result.done,
              typeof it.next,
              Object.getOwnPropertyNames(it).length,
              it.hasOwnProperty("next"),
              Object.getPrototypeOf(it) === g.prototype,
              Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf(it))) === Iterator.prototype
            ].join("|");
        "#;
        assert_eq!(
            eval_js(&mut realm, empty).expect("empty generator"),
            "true|true|true|true|function|0|false|true|true"
        );
        let helpers = r#"
            function* nums() { yield 1; yield 2; yield 3; }
            var taken = nums().take(2).toArray().join(",");
            var mapped = nums().map(function(x) { return x * 10; }).toArray().join(",");
            taken + "|" + mapped;
        "#;
        assert_eq!(
            eval_js(&mut realm, helpers).expect("iterator helpers"),
            "1,2|10,20,30"
        );
        let resume = r#"
            function* ids(a, b) {
              var x = yield a;
              yield x + b;
              return 9;
            }
            var gen = ids(1, 2);
            var first = gen.next();
            var second = gen.next(10);
            var third = gen.next();
            [first.value, first.done, second.value, second.done, third.value, third.done].join(":");
        "#;
        assert_eq!(
            eval_js(&mut realm, resume).expect("resume"),
            "1:false:12:false:9:true"
        );
    }

    #[test]
    fn generator_array_iterator_override_does_not_recurse() {
        let mut realm = make_realm();
        let src = r#"
            var original = Array.prototype[Symbol.iterator];
            Array.prototype[Symbol.iterator] = function*() { yield 1; };
            var [a] = [1];
            Array.prototype[Symbol.iterator] = original;
            a;
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("array override"), "1");
    }

    #[test]
    fn callable_proxy_routes_through_apply_trap() {
        let mut realm = make_realm();
        let src = r#"
            var seen = [];
            var target = function(x) { return x + 1; };
            var proxy = new Proxy(target, {
              apply: function(t, thisArg, args) {
                seen.push(t === target);
                seen.push(args[0]);
                return 40 + args[0];
              }
            });
            var direct = proxy(2);
            var fallbackProxy = new Proxy(function(x) { return x * 2; }, {});
            var fallback = fallbackProxy(21);
            [direct, fallback, seen.join(":")].join("|");
        "#;
        assert_eq!(
            eval_js(&mut realm, src).expect("proxy apply"),
            "42|42|true:2"
        );
    }

    #[test]
    fn object_get_prototype_of_proxy_does_not_probe_constructor() {
        let mut realm = make_realm();
        let src = r#"
            var log = [];
            var p = new Proxy({ x: 1 }, {
              getOwnPropertyDescriptor: function(t, k) {
                log.push("gopd:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
              },
              getPrototypeOf: function(t) {
                log.push("gpo");
                return Reflect.getPrototypeOf(t);
              }
            });
            var fp = new Proxy(function() {}, {
              getOwnPropertyDescriptor: function(t, k) {
                log.push("fgopd:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
              },
              getPrototypeOf: function(t) {
                log.push("fgpo");
                return Reflect.getPrototypeOf(t);
              }
            });
            Object.getPrototypeOf(p);
            Object.getPrototypeOf(fp);
            function* g() {}
            var isGenProto = Object.getPrototypeOf(g.prototype) === g().constructor.prototype;
            [log.join(","), isGenProto, typeof __ks_is_proxy].join("|");
        "#;
        assert_eq!(
            eval_js(&mut realm, src).expect("proxy gpo"),
            "gpo,fgpo|true|undefined"
        );
    }

    #[test]
    fn generator_suspension_records_track_state_transitions() {
        let sent = Value::from_i32(5);
        let mut record = GeneratorRecord::new();
        assert!(!record.is_done());
        assert_eq!(record.state, GeneratorState::SuspendedStart);
        assert_eq!(record.next(sent).expect("start"), GeneratorAction::Run);
        assert_eq!(record.state, GeneratorState::Executing);
        assert_eq!(record.yield_value(sent).expect("yield"), sent);
        assert_eq!(record.state, GeneratorState::SuspendedYield);
        assert_eq!(
            record.next(Value::UNDEFINED).expect("resume"),
            GeneratorAction::Run
        );
        assert_eq!(record.complete(sent), GeneratorAction::Done(sent));
        assert!(record.is_done());
        assert_eq!(
            record.next(sent).expect("done"),
            GeneratorAction::Done(Value::UNDEFINED)
        );
        assert_eq!(
            record.throw(sent).expect("throw-done"),
            GeneratorAction::Raise(sent)
        );
        let executing = GeneratorRecord {
            state: GeneratorState::Executing,
            saved: Vec::new(),
            awaiting: None,
        };
        let mut running = executing;
        assert_eq!(
            running.next(sent).expect_err("running").kind,
            ErrorKind::TypeError
        );
        let mut fresh = GeneratorRecord::new();
        assert_eq!(
            fresh.r#return(sent).expect("return"),
            GeneratorAction::Done(sent)
        );
        assert_eq!(fresh.state, GeneratorState::Completed);
        let mut yielded = GeneratorRecord::new();
        yielded.next(sent).expect("start");
        yielded.yield_value(sent).expect("yield");
        assert_eq!(
            yielded.throw(sent).expect("throw"),
            GeneratorAction::Raise(sent)
        );
        assert_eq!(yielded.state, GeneratorState::Executing);
    }

    #[test]
    fn generator_return_runs_finally_without_entering_catch_or_assigning_the_yield() {
        let src = r#"
            var log = [], obj = { value: 5 };
            function* g() {
                try {
                    try { obj.value = yield 1; log.push("continued"); }
                    catch (e) { log.push("caught"); }
                    finally { log.push("inner"); yield 2; }
                } finally { log.push("outer"); }
            }
            var it = g(), a = it.next(), b = it.return(9), c = it.next();
            [a.value, b.value, b.done, c.value, c.done, obj.value, log.join()].join("|")
        "#;
        assert_eq!(
            crate::eval_fresh(src).unwrap(),
            "1|2|false|9|true|5|inner,outer"
        );
    }

    #[test]
    fn generator_return_keeps_next_throw_and_disposal_distinct() {
        let src = r#"
            var log = [];
            function* g() {
                using resource = { [Symbol.dispose]() { log.push("dispose"); } };
                try { var x = yield 1; log.push(x); }
                catch (e) { log.push("caught:" + e); }
                finally { log.push("finally"); }
            }
            var a = g(), b = g(), c = g();
            a.next(); a.next(2);
            b.next(); b.throw(3);
            c.next(); log.push(c.return(4).value);
            log.join()
        "#;
        assert_eq!(
            crate::eval_fresh(src).unwrap(),
            "2,finally,dispose,caught:3,finally,dispose,finally,dispose,4"
        );
    }

    #[test]
    fn generator_return_closes_suspended_destructuring_once() {
        let src = r#"
            var log = [];
            function run(mode) {
                var iter = {
                    [Symbol.iterator]() { return this; },
                    next() { return { value: undefined, done: false }; },
                    return() {
                        log.push(this === iter && arguments.length === 0);
                        if (mode === 1) throw new Error("close");
                        return mode === 2 ? null : {};
                    }
                };
                function* g() { var x; [x = yield 1] = iter; log.push("continued"); }
                var it = g(); it.next();
                try { log.push(it.return(7).value); }
                catch (e) { log.push(e.name); }
                log.push(it.next().done);
            }
            run(0); run(1); run(2); log.join()
        "#;
        assert_eq!(
            crate::eval_fresh(src).unwrap(),
            "true,7,true,true,Error,true,true,TypeError,true"
        );
    }

    #[test]
    fn generator_return_closes_loop_then_finally_after_delegation() {
        let src = r#"
            var log = [];
            function* source() { try { yield 1; } finally { log.push("loop"); } }
            function* g() {
                try { for (var x of source()) { yield* [x]; } }
                finally { log.push("outer"); }
            }
            var it = g(); it.next(); var result = it.return(8);
            [result.value, result.done, log.join()].join("|")
        "#;
        assert_eq!(crate::eval_fresh(src).unwrap(), "8|true|loop,outer");
    }

    #[test]
    fn yield_star_delegates_lazily_and_closes_on_return() {
        let mut realm = make_realm();
        let src = r#"
            var log = [];
            var inner = {
              i: 0,
              next: function() {
                log.push("next");
                return { value: ++this.i, done: false };
              },
              return: function(v) {
                log.push("return:" + v);
                return { value: v, done: true };
              }
            };
            inner[Symbol.iterator] = function() { return inner; };
            function* g() { yield* inner; }
            var it = g();
            var a = it.next();
            var b = it.next();
            var c = it.return(9);
            var d = it.next();
            [a.value, b.value, c.value, c.done, d.done, log.join("|")].join(",");
        "#;
        assert_eq!(
            eval_js(&mut realm, src).expect("lazy yield*"),
            "1,2,9,true,true,next|next|return:9"
        );
        let missing_throw = r#"
            function* g() {
              try {
                var iter = {
                  next: function() { return { value: 1, done: false }; }
                };
                iter[Symbol.iterator] = function() { return iter; };
                yield* iter;
              } catch (e) { return e.name; }
            }
            var it = g();
            it.next();
            var r = it.throw(new Error("x"));
            r.value + "," + r.done;
        "#;
        assert_eq!(
            eval_js(&mut realm, missing_throw).expect("yield* throw"),
            "TypeError,true"
        );
    }

    #[test]
    fn async_generator_records_match_suspension_transitions() {
        let sent = Value::from_i32(9);
        let mut record = AsyncGeneratorRecord::new();
        assert_eq!(record.state, AsyncGeneratorState::SuspendedStart);
        assert_eq!(record.next(sent).expect("start"), GeneratorAction::Run);
        assert_eq!(record.yield_value(sent).expect("yield"), sent);
        assert_eq!(record.state, AsyncGeneratorState::SuspendedYield);
        assert_eq!(
            record.r#return(sent).expect("return"),
            GeneratorAction::Done(sent)
        );
        assert!(record.is_done());
        let mut throwing = AsyncGeneratorRecord {
            state: AsyncGeneratorState::SuspendedStart,
            saved: Vec::new(),
            awaiting: Some(sent),
        };
        assert_eq!(
            throwing.throw(sent).expect("throw"),
            GeneratorAction::Raise(sent)
        );
        assert_eq!(throwing.state, AsyncGeneratorState::Completed);
        let mut yielding = AsyncGeneratorRecord::new();
        yielding.next(sent).expect("start");
        yielding.yield_value(sent).expect("yield");
        assert_eq!(
            yielding.next(Value::UNDEFINED).expect("resume"),
            GeneratorAction::Run
        );
        assert_eq!(yielding.complete(sent), GeneratorAction::Done(sent));
    }

    #[test]
    fn iterator_helpers_close_only_after_their_own_failures() {
        let run = |setup: &str| {
            let source = format!(
                "(() => {{ let closed = 0; const make = (next) => ({{ __proto__: Iterator.prototype, \
                 next, return() {{ closed++; return {{}} }} }}); \
                 const boom = () => {{ throw 1 }}, one = () => ({{ done: false, value: 1 }}); \
                 let error = 'none'; try {{ {setup} }} catch (e) {{ error = e.name ?? e }} \
                 return error + ':' + closed }})()"
            );
            crate::eval_fresh(&source).expect(setup)
        };
        for (setup, want) in [
            ("make(boom).every(() => true)", "1:0"),
            ("make(boom).reduce(() => 1)", "1:0"),
            ("make(() => 0).map((x) => x).next()", "TypeError:0"),
            (
                "make(() => ({ get done() { throw 2 } })).filter(one).next()",
                "2:0",
            ),
            (
                "make(() => ({ get value() { throw 3 } })).drop(1).next()",
                "3:0",
            ),
            ("make(one).every(boom)", "1:1"),
            ("make(one).map(boom).next()", "1:1"),
            ("make(one).flatMap(() => ({ next: boom })).next()", "1:1"),
            ("make(one).flatMap(() => ({})).next()", "TypeError:1"),
            ("make(one).take(0n)", "TypeError:1"),
            ("make(one).take(1.5).next()", "none:0"),
        ] {
            assert_eq!(run(setup), want, "{setup}");
        }
    }

    #[test]
    fn generator_prototype_objects_and_parents() {
        let mut realm = make_realm();
        let rows: &[(&str, &str)] = &[
            (
                "var o={*m(){}}; [typeof o.m.prototype, Object.getPrototypeOf(o.m.prototype)===Object.getPrototypeOf(function*(){}.prototype), Object.getOwnPropertyNames(o.m.prototype).length, Object.getOwnPropertyDescriptor(o.m,'prototype').writable, Object.getOwnPropertyDescriptor(o.m,'prototype').enumerable, Object.getOwnPropertyDescriptor(o.m,'prototype').configurable].join()",
                "object,true,0,true,false,false",
            ),
            (
                "class C{*m(){}}; [typeof C.prototype.m.prototype, Object.getPrototypeOf(C.prototype.m.prototype)===Object.getPrototypeOf(function*(){}.prototype)].join()",
                "object,true",
            ),
            (
                "var o={async *m(){}}; [typeof o.m.prototype, Object.getPrototypeOf(o.m.prototype)===Object.getPrototypeOf(async function*(){}.prototype)].join()",
                "object,true",
            ),
            (
                "class D{async *m(){}}; [typeof D.prototype.m.prototype, Object.getPrototypeOf(D.prototype.m.prototype)===Object.getPrototypeOf(async function*(){}.prototype)].join()",
                "object,true",
            ),
            (
                "Object.getOwnPropertyNames(function*(){}.prototype).length",
                "0",
            ),
            (
                "Object.getOwnPropertyNames((function*(){}).prototype).length",
                "0",
            ),
            (
                "Object.getOwnPropertyNames(async function*(){}.prototype).length",
                "0",
            ),
            (
                "var o={m(){}}; [typeof o.m.prototype, 'prototype' in o.m].join()",
                "undefined,false",
            ),
            (
                "var o={async m(){}}; [typeof o.m.prototype, o.m.hasOwnProperty('prototype')].join()",
                "undefined,false",
            ),
            (
                "[typeof (function*(){}).prototype, typeof (async function*(){}).prototype].join()",
                "object,object",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                eval_js(&mut realm, source).expect(source),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn generator_and_async_function_prototypes() {
        let rows: &[(&str, &str)] = &[
            (
                "(function(){var AF=async function(){}.constructor;return [AF.name,AF.length,Object.getPrototypeOf(AF)===Function,typeof AF.prototype,AF.prototype.hasOwnProperty('length'),AF.prototype[Symbol.toStringTag],Object.getPrototypeOf(AF.prototype)===Function.prototype].join('|')})()",
                "AsyncFunction|1|true|object|false|AsyncFunction|true",
            ),
            (
                "(function(){var AF=async function(){}.constructor;var f=AF('a','await 1;');var g=new AF('a,b','await 1;');return [f.length,g.length,f.constructor===AF,Object.getPrototypeOf(f)===AF.prototype,f.hasOwnProperty('prototype')].join('|')})()",
                "1|2|true|true|false",
            ),
            (
                "(function(){async function foo(){};return [foo.hasOwnProperty('prototype'),String(foo.prototype),foo.constructor===Object.getPrototypeOf(foo).constructor,Object.getPrototypeOf(async function(){})===foo.constructor.prototype].join('|')})()",
                "false|undefined|true|true",
            ),
            (
                "(function(){var GF=Object.getPrototypeOf(function*(){}).constructor;function* g(){};function* h(){};return [g instanceof GF,h instanceof GF,new GF() instanceof GF,GF() instanceof GF,g.constructor===GF,Object.getPrototypeOf(g)===GF.prototype].join('|')})()",
                "true|true|true|true|true|true",
            ),
            (
                "(function(){var AGF=Object.getPrototypeOf(async function*(){}).constructor;async function* a(){};return [a instanceof AGF,new AGF() instanceof AGF,AGF() instanceof AGF,a.constructor===AGF,Object.getPrototypeOf(a)===AGF.prototype].join('|')})()",
                "true|true|true|true|true",
            ),
            (
                "(function(){var GF=Object.getPrototypeOf(function*(){}).constructor;var f=GF(';');return [f.prototype.hasOwnProperty('constructor'),Object.getPrototypeOf(f.prototype)===GF.prototype.prototype,Object.getPrototypeOf(f)===GF.prototype].join('|')})()",
                "false|true|true",
            ),
            (
                "(function(){var AGF=Object.getPrototypeOf(async function*(){}).constructor;var f=AGF();return [f.name,f.length,typeof f.prototype,Object.getPrototypeOf(f.prototype)===AGF.prototype.prototype,f.prototype.hasOwnProperty('constructor')].join('|')})()",
                "anonymous|0|object|true|false",
            ),
            (
                "(function(){class G extends Object.getPrototypeOf(function*(){}).constructor{};var g=new G(';');return [Object.keys(g.prototype).length,g.prototype.hasOwnProperty('constructor')].join('|')})()",
                "0|false",
            ),
            (
                "(function(){var GF=Object.getPrototypeOf(function*(){}).constructor;var g=new GF();var f=GF();return [GF.name,GF.length,Object.getPrototypeOf(GF.prototype)===Function.prototype,typeof GF.prototype.prototype].join('|')})()",
                "GeneratorFunction|1|true|object",
            ),
            (
                "(function(){var f=async function*(){};var p=Object.getPrototypeOf(f);return [typeof p.prototype,p.prototype===Object.getPrototypeOf(f.prototype),Object.prototype.toString.call(f)].join('|')})()",
                "object|true|[object AsyncGeneratorFunction]",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect(source),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn dynamic_function_constructors_stringify_as_source() {
        let rows: &[(&str, &str)] = &[
            (
                r#"(function(){var AF=async function(){}.constructor;return String(AF("a","b"))})()"#,
                "async function anonymous(a\n) {\nb\n}",
            ),
            (
                r#"(function(){var AF=async function(){}.constructor;return String(AF("a"," /* a */ b, c /* b */ //","/* c */ ; /* d */ //"))})()"#,
                "async function anonymous(a, /* a */ b, c /* b */ //\n) {\n/* c */ ; /* d */ //\n}",
            ),
            (
                r#"(function(){var AGF=async function*(){}.constructor;return String(AGF("a"," /* a */ b, c /* b */ //","/* c */ ; /* d */ //"))})()"#,
                "async function* anonymous(a, /* a */ b, c /* b */ //\n) {\n/* c */ ; /* d */ //\n}",
            ),
            (
                r#"(function(){var GF=Object.getPrototypeOf(function*(){}).constructor;return String(GF("a"," /* a */ b, c /* b */ //","/* c */ yield yield; /* d */ //"))})()"#,
                "function* anonymous(a, /* a */ b, c /* b */ //\n) {\n/* c */ yield yield; /* d */ //\n}",
            ),
            (
                r#"(function(){return String(Function("a"," /* a */ b, c /* b */ //","/* c */ ; /* d */ //"))})()"#,
                "function anonymous(a, /* a */ b, c /* b */ //\n) {\n/* c */ ; /* d */ //\n}",
            ),
            (
                r#"(function(){return String((function f(){}).bind(null))})()"#,
                "function () { [native code] }",
            ),
            (
                r#"(function(){return Function.prototype.toString.call(new Proxy(function(){},{}))})()"#,
                "function () { [native code] }",
            ),
            (
                "(function(){return String(Array)})()",
                "function Array() { [native code] }",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect(source),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn patched_get_prototype_of_is_not_constructible() {
        let rows: &[(&str, &str)] = &[
            (
                "(function(){try{new Object.getPrototypeOf({});return 'none'}catch(e){return e.name}})()",
                "TypeError",
            ),
            (
                "(function(){try{Reflect.construct(function(){},[],Object.getPrototypeOf);return true}catch(e){return false}})()",
                "false",
            ),
            (
                "(function(){var o=Object.create(null);return [Object.getPrototypeOf([])===Array.prototype,Object.getPrototypeOf(1)===Number.prototype,Object.getPrototypeOf(o)===null,Object.getPrototypeOf(Proxy.revocable({},{}).proxy)===Object.prototype,typeof Object.getPrototypeOf,Object.getPrototypeOf.length,Object.getPrototypeOf.name].join('|')})()",
                "true|true|true|true|function|1|getPrototypeOf",
            ),
            (
                "(function(){var G=function*(){};var g=G();return [Object.getPrototypeOf(g)===G.prototype, typeof Object.getPrototypeOf(function*(){})].join('|')})()",
                "true|object",
            ),
            (
                "(function(){var G=function*(){};var A=async function*(){};return [Object.getPrototypeOf(G)===Object.getPrototypeOf(eval('(function*(){})')), typeof Object.getPrototypeOf(A())].join('|')})()",
                "true|object",
            ),
            (
                "(function(){try{Object.getPrototypeOf(null);return 'none'}catch(e){return e.name}})()",
                "TypeError",
            ),
            (
                "(function(){try{Object.getPrototypeOf();return 'none'}catch(e){return e.name}})()",
                "TypeError",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect(source),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn iterator_prelude_object_graph() {
        let mut engine = crate::Engine::new().expect("engine");
        {
            let vm = &mut engine.realm_mut().vm;
            let values = [
                ("dumpIterator", "Iterator"),
                ("dumpIteratorProto", "\0ks_iterator_proto"),
                ("dumpGeneratorProto", "__ksGeneratorProto"),
                ("dumpGeneratorFuncProto", "__ks_generator_func_proto"),
                ("dumpAsyncGenProto", "__ks_async_gen_proto"),
                ("dumpAsyncGenFuncProto", "__ks_async_gen_func_proto"),
                ("dumpAsyncFuncProto", "__ks_async_func_proto"),
                ("dumpAsyncFromSyncProto", "__ks_async_from_sync_proto"),
            ];
            for (temp, hidden) in values {
                let source = vm.atoms.intern(hidden);
                let value = vm
                    .global_binding(source)
                    .map_or(Value::UNDEFINED, |binding| binding.value);
                let target = vm.atoms.intern(temp);
                vm.declare_global(target, value, true);
            }
        }
        let source = r#"(function () {
            var objects = [
              ["Iterator", dumpIterator],
              ["Iterator.prototype", dumpIteratorProto],
              ["GeneratorFunction", dumpGeneratorFuncProto.constructor],
              ["generatorFuncProto", dumpGeneratorFuncProto],
              ["generatorProto", dumpGeneratorProto],
              ["AsyncGeneratorFunction", dumpAsyncGenFuncProto.constructor],
              ["asyncGenFuncProto", dumpAsyncGenFuncProto],
              ["asyncGenProto", dumpAsyncGenProto],
              ["asyncIterProto", Object.getPrototypeOf(dumpAsyncGenProto)],
              ["AsyncFunction", dumpAsyncFuncProto.constructor],
              ["asyncFuncProto", dumpAsyncFuncProto],
              ["asyncFromSyncProto", dumpAsyncFromSyncProto],
              ["arrayIteratorProto", Object.getPrototypeOf([][Symbol.iterator]())]
            ];
            function labelOf(value) {
              for (var i = 0; i < objects.length; i++) {
                if (objects[i][1] === value) return objects[i][0];
              }
              return null;
            }
            function protoText(value) {
              var label = labelOf(value);
              if (label !== null) return label;
              if (value === Object.prototype) return "Object.prototype";
              if (value === Function.prototype) return "Function.prototype";
              return value === null ? "null" : typeof value;
            }
            function valueText(value) {
              var label = labelOf(value);
              if (label !== null) return "obj:" + label;
              if (typeof value === "function") return "fn:" + value.name + "/" + value.length;
              if (typeof value === "string") return "str:" + value;
              if (value === undefined) return "undefined";
              if (value === null) return "null";
              return typeof value + ":" + value;
            }
            function descriptorText(d) {
              if (d === undefined) return "missing";
              var e = d.enumerable ? "1" : "0";
              var c = d.configurable ? "1" : "0";
              if ("value" in d) {
                return "data:w" + (d.writable ? "1" : "0") + "e" + e + "c" + c + "=" + valueText(d.value);
              }
              return "acc:e" + e + "c" + c + ":get=" + valueText(d.get) + ";set=" + valueText(d.set);
            }
            function keyText(key) {
              return typeof key === "symbol" ? "[" + String(key) + "]" : key;
            }
            function dumpObject(entry) {
              var label = entry[0], object = entry[1];
              var names = Object.getOwnPropertyNames(object);
              var symbols = Object.getOwnPropertySymbols(object);
              var nameParts = [];
              for (var i = 0; i < names.length; i++) {
                var name = names[i];
                nameParts.push(name + ":" + descriptorText(Object.getOwnPropertyDescriptor(object, name)));
              }
              var symbolParts = [];
              for (var j = 0; j < symbols.length; j++) {
                var symbol = symbols[j];
                symbolParts.push(keyText(symbol) + ":" + descriptorText(Object.getOwnPropertyDescriptor(object, symbol)));
              }
              return label + "|proto=" + protoText(Object.getPrototypeOf(object))
                + "|extensible=" + Object.isExtensible(object)
                + "|names=" + nameParts.join(",")
                + "|symbols=" + symbolParts.join(",");
            }
            var lines = [];
            for (var k = 0; k < objects.length; k++) lines.push(dumpObject(objects[k]));
            return lines.join("\n");
          })()"#;
        let dump = engine.eval_script(source).expect("dump");
        let expected = r#"Iterator|proto=Function.prototype|extensible=true|names=length:data:w0e0c1=number:0,name:data:w0e0c1=str:Iterator,prototype:data:w0e0c0=obj:Iterator.prototype,from:data:w1e0c1=fn:from/1,concat:data:w1e0c1=fn:concat/0,zip:data:w1e0c1=fn:zip/1,zipKeyed:data:w1e0c1=fn:zipKeyed/1|symbols=
Iterator.prototype|proto=Object.prototype|extensible=true|names=constructor:acc:e0c1:get=fn:get constructor/0;set=fn:set constructor/1,map:data:w1e0c1=fn:map/1,filter:data:w1e0c1=fn:filter/1,take:data:w1e0c1=fn:take/1,drop:data:w1e0c1=fn:drop/1,flatMap:data:w1e0c1=fn:flatMap/1,reduce:data:w1e0c1=fn:reduce/1,toArray:data:w1e0c1=fn:toArray/0,forEach:data:w1e0c1=fn:forEach/1,some:data:w1e0c1=fn:some/1,every:data:w1e0c1=fn:every/1,find:data:w1e0c1=fn:find/1,includes:data:w1e0c1=fn:includes/1,join:data:w1e0c1=fn:join/1|symbols=[Symbol(Symbol.toStringTag)]:acc:e0c1:get=fn:get [Symbol.toStringTag]/0;set=fn:set [Symbol.toStringTag]/1,[Symbol(Symbol.iterator)]:data:w1e0c1=fn:[Symbol.iterator]/0,[Symbol(Symbol.dispose)]:data:w1e0c1=fn:[Symbol.dispose]/0
GeneratorFunction|proto=function|extensible=true|names=length:data:w0e0c1=number:1,name:data:w0e0c1=str:GeneratorFunction,prototype:data:w0e0c0=obj:generatorFuncProto|symbols=
generatorFuncProto|proto=Function.prototype|extensible=true|names=constructor:data:w0e0c1=obj:GeneratorFunction,prototype:data:w0e0c1=obj:generatorProto|symbols=[Symbol(Symbol.toStringTag)]:data:w0e0c1=str:GeneratorFunction
generatorProto|proto=Iterator.prototype|extensible=true|names=constructor:data:w0e0c1=obj:generatorFuncProto,next:data:w1e0c1=fn:next/1,return:data:w1e0c1=fn:return/1,throw:data:w1e0c1=fn:throw/1|symbols=[Symbol(Symbol.toStringTag)]:data:w0e0c1=str:Generator
AsyncGeneratorFunction|proto=function|extensible=true|names=length:data:w0e0c1=number:1,name:data:w0e0c1=str:AsyncGeneratorFunction,prototype:data:w0e0c0=obj:asyncGenFuncProto|symbols=
asyncGenFuncProto|proto=Function.prototype|extensible=true|names=constructor:data:w0e0c1=obj:AsyncGeneratorFunction,prototype:data:w0e0c1=obj:asyncGenProto|symbols=[Symbol(Symbol.toStringTag)]:data:w0e0c1=str:AsyncGeneratorFunction
asyncGenProto|proto=asyncIterProto|extensible=true|names=constructor:data:w0e0c1=obj:asyncGenFuncProto,next:data:w1e0c1=fn:next/1,return:data:w1e0c1=fn:return/1,throw:data:w1e0c1=fn:throw/1|symbols=[Symbol(Symbol.toStringTag)]:data:w0e0c1=str:AsyncGenerator
asyncIterProto|proto=Object.prototype|extensible=true|names=|symbols=[Symbol(Symbol.asyncIterator)]:data:w1e0c1=fn:[Symbol.asyncIterator]/0,[Symbol(Symbol.asyncDispose)]:data:w1e0c1=fn:[Symbol.asyncDispose]/0
AsyncFunction|proto=function|extensible=true|names=length:data:w0e0c1=number:1,name:data:w0e0c1=str:AsyncFunction,prototype:data:w0e0c0=obj:asyncFuncProto|symbols=
asyncFuncProto|proto=Function.prototype|extensible=true|names=constructor:data:w0e0c1=obj:AsyncFunction|symbols=[Symbol(Symbol.toStringTag)]:data:w0e0c1=str:AsyncFunction
asyncFromSyncProto|proto=asyncIterProto|extensible=true|names=next:data:w1e0c1=fn:next/1,return:data:w1e0c1=fn:return/1,throw:data:w1e0c1=fn:throw/1|symbols=
arrayIteratorProto|proto=Iterator.prototype|extensible=true|names=next:data:w1e0c1=fn:next/0|symbols=[Symbol(Symbol.toStringTag)]:data:w0e0c1=str:Array Iterator,[Symbol(Symbol.iterator)]:data:w1e0c1=fn:[Symbol.iterator]/0"#;
        assert_eq!(dump, expected);
    }
}
