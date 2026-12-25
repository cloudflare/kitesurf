// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-constructible native wrappers for Iterator helper and generator methods.

use crate::atom::Atom;
use crate::builtins::meta::MethodSpec;
use crate::builtins::prelude::{CaptureMode, PreludeExtra, PreludeOutput, PreludeSpec};
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
use crate::builtins::object::{define_data, is_callable, own_entry};
use crate::builtins::{array_get, array_len, err, with_roots};
use crate::error::{ErrorKind, JsError};
use crate::heap::FLAG_CTOR;
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::Value;
use crate::vm::{GenOp, Vm, generator_method};
use super::prelude::ITERATOR_HELPERS;

/// The values that the prelude hands to `ITERATOR_METHODS`.
pub(super) const SHARED_VALUES: &str = "\0ks_iterator_shared";
const HELPERS_CAPTURED: &str = "\0ks_iterator_helpers_captured";
pub(super) const CURRENT_RECORD: &str = "\0ks_iterator_current_record";
const BUILD_DYNAMIC: &str = "\0ks_build_dynamic_generator_function";

/// The intrinsics the helper prelude reads, as paths from the global object.
const HELPER_INTRINSICS: [&[&str]; 15] = [
    &["Function", "prototype", "apply"],
    &["Object", "getPrototypeOf"],
    &["Object", "getOwnPropertyDescriptor"],
    &["Object", "defineProperty"],
    &["Object", "setPrototypeOf"],
    &["Promise"],
    &["Promise", "resolve"],
    &["Promise", "prototype", "then"],
    &["TypeError"],
    &["Proxy"],
    &["Reflect", "construct"],
    &["Reflect", "set"],
    &["Reflect", "deleteProperty"],
    &["String"],
    &["eval"],
];

#[rustfmt::skip]
const HELPER_EXTRAS: [PreludeExtra; 4] = [
    PreludeExtra::Global("__ks_promise_resolve"),
    PreludeExtra::Global("__ks_promise_then"),
    PreludeExtra::Global("__ks_promise_capability"),
    PreludeExtra::Global("__ks_set_function_source"),
];

#[rustfmt::skip]
const HELPERS_OUTPUTS: [PreludeOutput; 8] = [
    PreludeOutput::Index {
        index: 0,
        name: "__ks_iter_impl_async_from_sync_next",
        hidden: false,
    },
    PreludeOutput::Index {
        index: 1,
        name: "__ks_iter_impl_async_from_sync_return",
        hidden: false,
    },
    PreludeOutput::Index {
        index: 2,
        name: "__ks_iter_impl_async_from_sync_throw",
        hidden: false,
    },
    PreludeOutput::Index {
        index: 4,
        name: "__ks_iter_impl_symbol_dispose",
        hidden: false,
    },
    PreludeOutput::Index {
        index: 6,
        name: "__ks_iter_impl_async_iter_dispose",
        hidden: false,
    },
    PreludeOutput::Index {
        index: 7,
        name: "__ks_generator_function_impl",
        hidden: false,
    },
    PreludeOutput::Index {
        index: 8,
        name: "__ks_async_generator_function_impl",
        hidden: false,
    },
    PreludeOutput::Index {
        index: 9,
        name: BUILD_DYNAMIC,
        hidden: true,
    },
];

#[rustfmt::skip]
const HELPERS_SPEC: PreludeSpec = PreludeSpec {
    source: ITERATOR_HELPERS,
    capture: CaptureMode::Paths {
        intrinsics: &HELPER_INTRINSICS,
        extras: &HELPER_EXTRAS,
    },
    captured: HELPERS_CAPTURED,
    prefix: &[SHARED_VALUES, CURRENT_RECORD],
    outputs: &HELPERS_OUTPUTS,
    result_name: "",
    result_hidden: false,
};

#[optimize(size)]
fn call_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    hidden_name: &str,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &arg in args {
            vm.root_temp(arg);
        }
        let atom = vm.atoms.intern(hidden_name);
        if vm.global_binding(atom).is_none() {
            if is_helper_impl(hidden_name) {
                compile_helpers(vm, host)?;
            } else {
                compile_methods(vm, host)?;
            }
        }
        let func = binding_value(vm, atom).ok_or_else(|| missing("iterator implementation"))?;
        vm.root_temp(func);
        vm.call_value(func, this, args, host)
    })
}

fn missing(what: &str) -> JsError {
    JsError::new(ErrorKind::InternalError, format!("{what} missing"))
}

fn binding_value(vm: &Vm, atom: Atom) -> Option<Value> {
    vm.global_binding(atom).map(|binding| binding.value)
}

fn is_helper_impl(name: &str) -> bool {
    name.starts_with("__ks_iter_impl_async_from_sync_")
        || name.starts_with("__ks_iter_impl_async_iter_")
        || name.starts_with("__ks_iter_impl_symbol_")
        || name == "__ks_generator_function_impl"
        || name == "__ks_async_generator_function_impl"
}

/// Collects the intrinsics the helper prelude reads while the realm is built.
#[rustfmt::skip]
pub(super) fn capture_helpers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    HELPERS_SPEC.capture(vm, host)
}

/// Compiles the helper bodies of the iterator prelude on first use.
#[rustfmt::skip]
fn compile_helpers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    HELPERS_SPEC.ensure(vm, host).map(|_| ())
}

#[optimize(size)]
fn mark_non_constructible_fn(vm: &mut Vm, value: Value) {
    if let Some(id) = value.as_object() {
        let mut header = vm.heap.header(id);
        header.flags = (header.flags & !FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(id, &header);
        let prototype_atom = Atom::PROTOTYPE;
        if own_entry(vm, id, prototype_atom).is_some() {
            crate::vm::property_cold::forget_own_property(vm, id, prototype_atom);
        }
    }
}

#[optimize(size)]
fn iterator_constructor_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(super::ITERATOR_CTOR_HIDDEN);
    Ok(binding_value(vm, atom).unwrap_or(Value::UNDEFINED))
}

#[optimize(size)]
fn iterator_tag_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(crate::builtins::sval(vm, "Iterator"))
}

#[optimize(size)]
fn weird_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    key: Atom,
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        vm.root_temp(value);
        let Some(this_id) = this.as_object() else {
            return Err(err(
                ErrorKind::TypeError,
                "Iterator prototype setter requires an object",
            ));
        };
        let proto_atom = vm.atoms.intern(super::ITERATOR_PROTO_HIDDEN);
        let home = binding_value(vm, proto_atom).and_then(|value| value.as_object());
        if home == Some(this_id) {
            return Err(err(
                ErrorKind::TypeError,
                "cannot set property on Iterator.prototype",
            ));
        }
        if own_entry(vm, this_id, key).is_none() {
            let _ = define_data(vm, this_id, key, value, PropertyFlags::DEFAULT)?;
            return Ok(Value::UNDEFINED);
        }
        let written = crate::vm::set_property(vm, host, this, key, value, true)?;
        if !written {
            return Err(err(ErrorKind::TypeError, "cannot set property"));
        }
        Ok(Value::UNDEFINED)
    })
}

macro_rules! weird_setter {
    ($name:ident, $key:expr) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            weird_set(vm, host, this, args, $key)
        }
    };
}

weird_setter!(iterator_constructor_set, Atom::CONSTRUCTOR);
weird_setter!(iterator_tag_set, Atom::from_symbol(SYMBOL_TO_STRING_TAG));

#[optimize(size)]
fn shared_is_object(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    Ok(if value.as_object().is_some() {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

#[optimize(size)]
fn shared_is_callable(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    Ok(if is_callable(vm, value) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

#[optimize(size)]
fn shared_reflect_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let func = args.first().copied().unwrap_or(Value::UNDEFINED);
        let this_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let list = args.get(2).copied().unwrap_or(Value::UNDEFINED);
        vm.root_temp(func);
        vm.root_temp(this_arg);
        vm.root_temp(list);
        let mut values = Vec::new();
        if let Some(id) = list.as_object() {
            values.extend((0..array_len(vm, id)).map(|index| array_get(vm, id, index)));
        }
        vm.call_value(func, this_arg, &values, host)
    })
}

#[optimize(size)]
fn shared_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let target = args.first().copied().unwrap_or(Value::UNDEFINED);
        let name_value = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let func = args.get(2).copied().unwrap_or(Value::UNDEFINED);
        let length_value = args.get(3).copied().unwrap_or(Value::from_i32(0));
        vm.root_temp(target);
        vm.root_temp(name_value);
        vm.root_temp(func);
        vm.root_temp(length_value);
        let name_text = crate::builtins::to_text(vm, host, name_value)?;
        let name_atom = vm.atoms.intern(&name_text);
        let length = length_value
            .as_i32()
            .or_else(|| length_value.as_f64().map(|value| value as i32))
            .unwrap_or(0)
            .max(0) as u32;
        let configurable = PropertyFlags::CONFIGURABLE;
        if let Some(func_id) = func.as_object() {
            let name = crate::builtins::sval(vm, &name_text);
            vm.root_temp(name);
            let _ = define_data(vm, func_id, Atom::NAME, name, configurable)?;
            let length_value = Value::from_i32(length as i32);
            let _ = define_data(vm, func_id, Atom::LENGTH, length_value, configurable)?;
            mark_non_constructible_fn(vm, func);
        }
        if let Some(target_id) = target.as_object() {
            let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
            let _ = define_data(vm, target_id, name_atom, func, flags)?;
        }
        Ok(func)
    })
}

#[optimize(size)]
fn async_function_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        for &arg in args {
            vm.root_temp(arg);
        }
        let new_target = if let Some(target) = crate::vm::context_new_target(vm, this) {
            crate::vm::mark_new_target_prototype_read(vm, host, this);
            target
        } else if crate::builtins::number::is_construct_call(vm, this, async_function_ctor) {
            this
        } else {
            Value::UNDEFINED
        };
        vm.root_temp(new_target);
        let atom = vm.atoms.intern(BUILD_DYNAMIC);
        if vm.global_binding(atom).is_none() {
            compile_helpers(vm, host)?;
        }
        let build = binding_value(vm, atom).ok_or_else(|| missing("dynamic generator builder"))?;
        vm.root_temp(build);
        let args_array = crate::builtins::make_array(vm, args)?;
        vm.root_temp(args_array);
        let kind = Value::from_i32(3);
        vm.call_value(
            build,
            Value::UNDEFINED,
            &[kind, args_array, new_target],
            host,
        )
    })
}

pub(super) mod wiring;
use wiring::compile_methods;
pub(super) use wiring::{build_iterator_objects, install_iterator_natives};

macro_rules! impl_wrapper {
    ($fn_name:ident, $impl_name:literal) => {
        fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            call_impl(vm, host, $impl_name, this, args)
        }
    };
    ($fn_name:ident, op $op:expr) => {
        fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            generator_method(vm, host, this, args, $op)
        }
    };
}

impl_wrapper!(map, "__ks_iter_impl_map");
impl_wrapper!(filter, "__ks_iter_impl_filter");
impl_wrapper!(take, "__ks_iter_impl_take");
impl_wrapper!(drop, "__ks_iter_impl_drop");
impl_wrapper!(flat_map, "__ks_iter_impl_flatMap");
impl_wrapper!(reduce, "__ks_iter_impl_reduce");
impl_wrapper!(to_array, "__ks_iter_impl_toArray");
impl_wrapper!(for_each, "__ks_iter_impl_forEach");
impl_wrapper!(some, "__ks_iter_impl_some");
impl_wrapper!(every, "__ks_iter_impl_every");
impl_wrapper!(find, "__ks_iter_impl_find");
impl_wrapper!(includes, "__ks_iter_impl_includes");
impl_wrapper!(join, "__ks_iter_impl_join");
impl_wrapper!(chunks, "__ks_iter_impl_chunks");
impl_wrapper!(windows, "__ks_iter_impl_windows");
impl_wrapper!(from, "__ks_iter_impl_from");
impl_wrapper!(concat, "__ks_iter_impl_concat");
impl_wrapper!(zip, "__ks_iter_impl_zip");
impl_wrapper!(zip_keyed, "__ks_iter_impl_zipKeyed");
fn symbol_iterator(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(this)
}
impl_wrapper!(symbol_dispose, "__ks_iter_impl_symbol_dispose");
impl_wrapper!(gen_next, op GenOp::Next);
impl_wrapper!(gen_return, op GenOp::Return);
impl_wrapper!(gen_throw, op GenOp::Throw);
impl_wrapper!(async_from_sync_next, "__ks_iter_impl_async_from_sync_next");
impl_wrapper!(
    async_from_sync_return,
    "__ks_iter_impl_async_from_sync_return"
);
impl_wrapper!(
    async_from_sync_throw,
    "__ks_iter_impl_async_from_sync_throw"
);
fn async_iter_iterator(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(this)
}
impl_wrapper!(async_iter_dispose, "__ks_iter_impl_async_iter_dispose");
impl_wrapper!(generator_function_ctor, "__ks_generator_function_impl");
impl_wrapper!(
    async_generator_function_ctor,
    "__ks_async_generator_function_impl"
);

#[rustfmt::skip]
const PROTO_METHODS: [MethodSpec; 13] = [
    MethodSpec::named("map", map, 1),
    MethodSpec::named("filter", filter, 1),
    MethodSpec::named("take", take, 1),
    MethodSpec::named("drop", drop, 1),
    MethodSpec::named("flatMap", flat_map, 1),
    MethodSpec::named("reduce", reduce, 1),
    MethodSpec::named("toArray", to_array, 0),
    MethodSpec::named("forEach", for_each, 1),
    MethodSpec::named("some", some, 1),
    MethodSpec::named("every", every, 1),
    MethodSpec::named("find", find, 1),
    MethodSpec::named("includes", includes, 1),
    MethodSpec::named("join", join, 1),
];

#[rustfmt::skip]
const PROPOSAL_METHODS: [MethodSpec; 2] = [
    MethodSpec::named("chunks", chunks, 1),
    MethodSpec::named("windows", windows, 1),
];

#[rustfmt::skip]
const STATIC_METHODS: [MethodSpec; 4] = [
    MethodSpec::named("from", from, 1),
    MethodSpec::named("concat", concat, 0),
    MethodSpec::named("zip", zip, 1),
    MethodSpec::named("zipKeyed", zip_keyed, 1),
];

#[cfg(test)]
mod tests {
    #[test]
    fn iterator_constructor_rejects_direct_calls_and_construction() {
        let source = r#"(() => {
          var thrown = [];
          try { new Iterator(); } catch (e) { thrown.push(e instanceof TypeError); }
          try { new Iterator(1); } catch (e) { thrown.push(e instanceof TypeError); }
          try { Iterator(); } catch (e) { thrown.push(e instanceof TypeError); }
          class Sub extends Iterator {}
          var sub = new Sub();
          return [thrown.join(","), sub instanceof Sub, sub instanceof Iterator].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("iterator ctor"),
            "true,true,true|true|true"
        );
    }

    /// Runs `setup` before the first call of a method, which is when the bodies are compiled.
    #[test]
    fn methods_compiled_late_use_the_values_of_the_fresh_realm() {
        for setup in [
            "",
            "Object.create = Object.defineProperty = function () { throw 1 };",
            "globalThis.Iterator = null;",
            "Object.defineProperty(Object.prototype, 'map', { set() { throw 1 }, configurable: true });",
        ] {
            let source = format!(
                "{setup} function* g() {{ yield 1; yield 2; yield 3 }} \
                 var helper = g().map(function (x) {{ return x * 2 }}); \
                 var names = Object.getOwnPropertyNames(Object.getPrototypeOf(helper)); \
                 [helper.toArray(), g().drop(1).take(1).toArray(), names].join('|')"
            );
            assert_eq!(
                crate::eval_fresh(&source).expect(setup),
                "2,4,6|2|next,return",
                "{setup}"
            );
        }
    }

    #[test]
    fn method_bodies_are_not_visible_to_the_page() {
        let source = r#"
            var stack;
            function* g() { yield 1 }
            g().forEach(function callback() { stack = new Error("x").stack });
            [stack.includes("callback"), /applyOrClose|callMethod|reflectApply/.test(stack),
             Iterator.prototype.map.name, Iterator.prototype.map.length,
             "prototype" in g().map(String).next, typeof __ks_iter_impl_map].join()
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("page view"),
            "true,false,map,1,false,undefined"
        );
    }

    #[test]
    fn helper_bodies_use_the_intrinsics_of_the_fresh_realm() {
        let source = r#"
            var GF = Object.getPrototypeOf(function* () {}).constructor;
            var AF = Object.getPrototypeOf(async function () {}).constructor;
            Object.defineProperty = Object.getOwnPropertyDescriptor = function () { throw new Error('page'); };
            Object.setPrototypeOf = Object.getPrototypeOf = function () { throw new Error('page'); };
            globalThis.String = function () { throw new Error('page'); };
            globalThis.eval = function () { throw new Error('page'); };
            globalThis.Proxy = function () { throw new Error('page'); };
            globalThis.TypeError = function () { throw new Error('page'); };
            globalThis.Reflect = {
              set: function () { throw new Error('page'); },
              deleteProperty: function () { throw new Error('page'); }
            };
            var gen = new GF('a', 'yield a');
            var asyncFn = new AF('a', 'return a');
            var out = [typeof gen, gen.name, gen.length, gen(4).next().value,
                       typeof asyncFn, asyncFn.name, asyncFn.length].join('|');
            out;
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("generator helpers"),
            "function|anonymous|1|4|function|anonymous|1"
        );
    }

    #[test]
    fn async_from_sync_uses_the_promise_of_the_fresh_realm() {
        let mut engine = crate::Engine::new().expect("engine");
        let setup = r#"
            var log = [];
            Promise.resolve = function () { throw new Error('page resolve'); };
            Promise.prototype.then = function () { throw new Error('page then'); };
            globalThis.Promise = null;
            globalThis.TypeError = function () { throw new Error('page'); };
            (async function () {
              for await (var value of [1, 2]) { log.push(value); }
              log.push('done');
            })();
        "#;
        engine.eval_script(setup).expect("setup");
        assert_eq!(
            engine.eval_script("log.join(',')").expect("log"),
            "1,2,done"
        );
    }

    #[test]
    fn symbol_dispose_uses_the_intrinsics_of_the_fresh_realm() {
        let source = r#"
            var log = [];
            var dispose = Iterator.prototype[Symbol.dispose];
            var identity = Iterator.prototype[Symbol.iterator];
            Object.defineProperty = function () { throw new Error('page'); };
            globalThis.TypeError = function () { throw new Error('page'); };
            var object = { return: function () { log.push('closed'); return {}; } };
            dispose.call(object);
            [identity.call(object) === object, log.join(',')].join('|');
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("symbol helpers"),
            "true|closed"
        );
    }

    #[test]
    fn symbol_iterator_methods_are_native_and_skip_prelude() {
        let mut engine = crate::Engine::new().expect("engine");
        let source = r#"
(() => {
  const iterProto = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
  async function* g() {}
  const asyncIterProto = Object.getPrototypeOf(Object.getPrototypeOf(g.prototype));
  const check = (proto, sym) => {
    const d = Object.getOwnPropertyDescriptor(proto, sym);
    const f = d.value;
    const nd = Object.getOwnPropertyDescriptor(f, "name");
    const ld = Object.getOwnPropertyDescriptor(f, "length");
    let ctor = "ok";
    try { new f(); } catch (e) { ctor = e.name; }
    return [
      d.writable, d.enumerable, d.configurable, f.name, f.length,
      nd.configurable, nd.writable, ld.configurable, ld.writable,
      f.call(42), f.call(null), f.call(undefined), ctor,
    ].join(",");
  };
  return check(iterProto, Symbol.iterator) + "|" +
    check(asyncIterProto, Symbol.asyncIterator);
})()
"#;
        assert_eq!(
            engine.eval_script(source).expect("descriptors"),
            concat!(
                "true,false,true,[Symbol.iterator],0,true,false,true,false,42,,,TypeError|",
                "true,false,true,[Symbol.asyncIterator],0,true,false,true,false,42,,,TypeError"
            )
        );
        let source = "Array.from(new Map([['a', 1]]).values()).join(',') + '|' + \
                      [...new Set([2, 3]).values()].join(',')";
        assert_eq!(engine.eval_script(source).expect("walk"), "1|2,3");
        let atom = engine
            .realm_mut()
            .vm
            .atoms
            .intern("__ks_iter_impl_symbol_dispose");
        assert!(engine.realm().vm.global_binding(atom).is_none());
    }
}
