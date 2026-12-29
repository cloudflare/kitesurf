// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Array.from` and `Array.of` constructors over iterables and array-likes.

use super::*;
use crate::vm::{NATIVE_WORK_PER_STEP, advance_builtin, construct_value_inner, value_is_constructor};

/// Native stack units array-like collection charges while it runs page code. One unit is the
/// guarded call's own; the rest is added to the budget so nested calls keep their own price.
pub(crate) const ARRAY_LIKE_WEIGHT: u32 = 3;

pub(super) fn array_from(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let items = arg(args, 0);
    if items.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Array.from requires an array-like or iterable object",
        ));
    }
    let mapfn = arg(args, 1);
    if !mapfn.is_undefined() {
        require_callable(vm, mapfn)?;
    }
    let this_arg = arg(args, 2);
    let plain_target =
        this.as_object() == vm.intrinsics.array_ctor || !value_is_constructor(vm, this)?;
    if mapfn.is_undefined() && plain_target {
        }
    }
        && !mapfn.is_undefined()
        && plain_target
        return from_plain_set_mapped(vm, host, items, set_id, mapfn, this_arg);
    with_roots(vm, |vm| {
        vm.root_temp(items);
        vm.root_temp(mapfn);
        vm.root_temp(this_arg);
        vm.root_temp(this);
        let iterator_atom = Atom::from_symbol(SYMBOL_ITERATOR);
        let method = get_property(vm, host, items, iterator_atom)?;
        if !method.is_nullish() && !is_callable(vm, method) {
            return Err(err(
                ErrorKind::TypeError,
                "iterator method is not a function",
            ));
        }
        if !method.is_nullish() {
            vm.root_temp(method);
            let target = if value_is_constructor(vm, this)? {
                construct_value_inner(vm, host, this, &[])?
            } else {
                array_with_len(vm, 0)?
            };
            vm.root_temp(target);
            let iterator = vm.call_value(method, items, &[], host)?;
            vm.root_temp(iterator);
            from_iterable(vm, host, iterator, mapfn, this_arg, target)?;
            return Ok(target);
        }
        from_array_like(vm, host, items, mapfn, this_arg, this)
    })
}

        with_callback_dyn(vm, host, mapfn, this_arg, &mut |vm, host, mapper| {
                    return Ok(());
                let mapped = match mapper.call(vm, host, &[value, index_key(index)]) {
        })?;
        Ok(target)
#[optimize(size)]
fn close_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    error: &crate::error::JsError,
) {
    let thrown = vm.take_thrown_value(error);
    if let Ok(method) = get_property(vm, host, iterator, return_atom)
        && is_callable(vm, method)
    {
        let _ = vm.call_value(method, iterator, &[], host);
    }
    if let Some(value) = thrown {
        vm.record_thrown_value(error.clone(), value);
    }
}

#[optimize(size)]
    let done = crate::vm::step_property(vm, host, step, Atom::DONE)?;
    crate::vm::step_property(vm, host, step, Atom::VALUE).map(Some)
#[optimize(size)]
#[optimize(size)]
fn construct_with_len(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    len: u64,
) -> R<Value> {
    if value_is_constructor(vm, this)? {
        return construct_value_inner(vm, host, this, &[Value::from_number(len as f64)]);
    }
    let len = u32::try_from(len).map_err(|_| err(ErrorKind::RangeError, "Invalid array length"))?;
    array_with_len(vm, len)
}

#[optimize(size)]
fn with_mapper<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mapfn: Value,
    this_arg: Value,
    body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, Option<&Callback>) -> R<T>,
) -> R<T> {
    let mut body = Some(body);
    let mut out = None;
    with_callback_dyn(vm, host, mapfn, this_arg, &mut |vm, host, mapper| {
        if let Some(run) = body.take() {
            if mapfn.is_undefined() {
                out = Some(run(vm, host, None)?);
            } else {
                let Some(guard) = crate::vm::NativeCallGuard::enter_weighted(vm, 2) else {
                    return Err(err(
                        ErrorKind::RangeError,
                        "Maximum call stack size exceeded",
                    ));
                };
                out = Some(run(&mut *guard.vm, host, Some(mapper))?);
            }
        }
        Ok(())
    })?;
    out.ok_or_else(|| err(ErrorKind::InternalError, "callback body did not run"))
}

#[optimize(size)]
fn from_iterable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    mapfn: Value,
    this_arg: Value,
    target: Value,
) -> R<()> {
    if !iterator.is_object() {
        return Err(err(ErrorKind::TypeError, "iterator is not an object"));
    }
    if !is_callable(vm, next) {
        return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
    }
    vm.root_temp(next);
    with_mapper(vm, host, mapfn, this_arg, |vm, host, mapper| {
            vm.charge_work(NATIVE_WORK_PER_STEP)?;
            };
                close_iterator(vm, host, iterator, &error);
                return Err(error);
            }
                .ok_or_else(|| err(ErrorKind::RangeError, "Invalid array length"))?;
        }
}

fn with_array_like_weight<T>(vm: &mut Vm, run: impl FnOnce(&mut Vm) -> R<T>) -> R<T> {
    let guard = crate::vm::StackWeightGuard::enter(vm, ARRAY_LIKE_WEIGHT - 1);
    run(&mut *guard.vm)
}

#[optimize(size)]
fn from_array_like(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: Value,
    mapfn: Value,
    this_arg: Value,
    this: Value,
) -> R<Value> {
    let len = with_array_like_weight(vm, |vm| length_of(vm, host, items))?;
    let target = construct_with_len(vm, host, this, len)?;
    vm.root_temp(target);
    with_mapper(vm, host, mapfn, this_arg, |vm, host, mapper| {
            let value = with_array_like_weight(vm, |vm| value_at(vm, host, items, index))?;
    Ok(target)
}

    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: u64,
        Some(mapper) => mapper.call(vm, host, &[value, index_key(index)])?,
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;

    #[test]
    fn huge_array_lengths_and_indices_avoid_dense_allocation() {
        assert_eq!(
            crate::eval_fresh("new Array(4294967295).length").expect("length"),
            "4294967295"
        );
        assert_eq!(
            crate::eval_fresh("let a = []; a[4294967294] = 1; a[4294967294]").expect("index"),
            "1"
        );
        assert_eq!(
            crate::eval_fresh("let a = []; a[4294967294] = 1; a.length").expect("length"),
            "4294967295"
        );
        assert_eq!(
            crate::eval_fresh("Object.defineProperty([], 'length', { value: 4294967295 }).length")
                .expect("define length"),
            "4294967295"
        );
    }

    #[test]
    fn array_from_array_like_charges_native_stack_units() {
        use crate::DefaultHost;
        use crate::error::JsError;
        use crate::host::HostHooks;
        use crate::realm::Realm;
        use crate::value::Value;
        use crate::vm::{NativeFnPtr, Vm};
        fn probe(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::from_i32(vm.stack_weight as i32))
        }
        let mut realm = Realm::new().expect("realm");
        let mut host = DefaultHost;
        let atom = realm.vm.intern("probe");
        let value = realm.vm.register_native(atom, probe as NativeFnPtr);
        realm.vm.declare_global(atom, value, true);
        let source = r#"
            globalThis.__w = 0;
            const o = { length: { valueOf: function () { globalThis.__w = probe(); return 0; } } };
            Array.from(o);
            globalThis.__w + ":" + probe()
        "#;
        let value = realm.vm.eval_source(source, &mut host).expect("eval");
        let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
            .expect("string value");
        let text = realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(text.as_string().expect("string"));
        assert_eq!(text, format!("{}:0", super::ARRAY_LIKE_WEIGHT));
    }

    #[test]
    fn array_from_iterable_and_packed_array_charge_only_their_own_guards() {
        use crate::DefaultHost;
        use crate::error::JsError;
        use crate::host::HostHooks;
        use crate::realm::Realm;
        use crate::value::Value;
        use crate::vm::{NativeFnPtr, Vm};
        fn probe(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::from_i32(vm.stack_weight as i32))
        }
        let mut realm = Realm::new().expect("realm");
        let mut host = DefaultHost;
        let atom = realm.vm.intern("probe");
        let value = realm.vm.register_native(atom, probe as NativeFnPtr);
        realm.vm.declare_global(atom, value, true);
        let source = r#"
            globalThis.__w = 0;
            function* g() { yield 1; }
            Array.from(g(), (x) => { globalThis.__w = probe(); return x; });
            const iterable = globalThis.__w;
            Array.from([1], (x) => { globalThis.__w = probe(); return x; });
            iterable + ":" + globalThis.__w + ":" + probe()
        "#;
        let value = realm.vm.eval_source(source, &mut host).expect("eval");
        let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
            .expect("string value");
        let text = realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(text.as_string().expect("string"));
        assert_eq!(text, "3:3:0");
    }

    #[test]
    fn from_array_like_sets_result_length() {
        let rows: &[(&str, &str)] = &[
            (
                "function C(arg){ this.args = arguments } C.from = Array.from; var c = C.from({length: 1, 0: \"zero\"}); c.args[0] + \":\" + c.length + \":\" + c[0]",
                "1:1:zero",
            ),
            (
                "var o = Array.from.call(Object, {length: 0}); Object.getOwnPropertyNames(o).join(\",\") + \":\" + o.length",
                "length:0",
            ),
            (
                "var d = Array.from.call(Date, [\"A\", \"B\"]); [d.length, d[0], d[1]].join(\",\")",
                "2,A,B",
            ),
            (
                "function C(){ Object.preventExtensions(this) } C.from = Array.from; try { C.from({length: 1, 0: 1}); \"no\" } catch (e) { e.constructor.name }",
                "TypeError",
            ),
            (
                "var a = Array.from({length: 2, 0: 10, 1: 20}); a.join(\",\") + \":\" + a.length",
                "10,20:2",
            ),
            (
                "var o = Array.from({length: 1, 0: \"x\"}); Object.getOwnPropertyDescriptor(o, \"length\").writable",
                "true",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect("eval"),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn create_data_property_or_throw_overwrites_own_indices() {
        let rows: &[(&str, &str)] = &[
            (
                "function C(){ this[0] = 0; this[1] = 0 } C.from = Array.from; var c = C.from([10, 20]); [c[0], c[1], c.length].join(\",\")",
                "10,20,2",
            ),
            (
                "function C(){ this[0] = 0; this[1] = 0 } C.from = Array.from; var c = C.from({length: 2, 0: 10, 1: 20}); [c[0], c[1], c.length].join(\",\")",
                "10,20,2",
            ),
            (
                "var obj; function C2(){ obj = this; this[0]=this[1]=this[2]=this[3]=0; Object.preventExtensions(this) } C2.from = Array.from; try { C2.from([0,10,20,30]); \"no\" } catch (e) { [0,1,2,3].map(function(i){ return obj[i] }).join(\",\") + \" \" + e.constructor.name }",
                "0,10,20,30 TypeError",
            ),
            (
                "function C(){} C.from = Array.from; var c = C.from([1,2]); [c[0], c[1], c.length].join(\",\")",
                "1,2,2",
            ),
            (
                "function C(){ Object.defineProperty(this, \"0\", {value: 0, writable: false}) } C.from = Array.from; try { C.from([1]); \"no\" } catch (e) { e.constructor.name }",
                "TypeError",
            ),
            (
                "[1, , 3].map(function(x){ return x * 2 }).join(\",\")",
                "2,,6",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(
                crate::eval_fresh(source).expect("eval"),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn a_built_in_that_is_no_constructor_gives_an_array() {
        for receiver in [
            "Object.getPrototypeOf",
            "Iterator.prototype.map",
            "Math.max",
            "() => 1",
        ] {
            let source = format!(
                "Array.isArray(Array.from.call({receiver}, [1])) + '|' + Array.isArray(Array.of.call({receiver}, 1))"
            );
            assert_eq!(
                crate::eval_fresh(&source).as_deref(),
                Ok("true|true"),
                "{receiver}"
            );
        }
    }

    #[test]
    fn change_by_copy_rejects_huge_array_like_length() {
        let error = crate::eval_fresh("Array.prototype.toReversed.call({ length: 4294967296 })")
            .expect_err("huge length");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }

    #[test]
    fn infinite_iterator_hits_the_runtime_limit() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine
            .eval_script(
                "var it={ [Symbol.iterator](){ return { next(){ return { value:{}, done:false }; } }; } }; \
                 Array.from(it);",
            )
            .expect_err("infinite iterator");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }
    #[test]
    fn plain_sources_are_collected_for_from_and_spread() {
        let source = r#"
(() => {
  const out = [];
  const list = ["a", "b", "c"];
  const text = "a😀b";
  out.push(Array.from(text).join(","), [...text].join(","));
  out.push(Array.from(list).join(","), [...list].join(","));
  out.push(Array.from(list.keys()).join(","), [...list.keys()].join(","));
  out.push(Array.from(list.values()).join(","), [...list.values()].join(","));
  out.push(Array.from(list.entries()).map((p) => p.join(":")).join(","));
  out.push([...list.entries()].map((p) => p.join(":")).join(","));
  const part = list.values();
  part.next();
  out.push(Array.from(part).join(","), String(part.next().done));
  const bytes = new Uint8Array([7, 8, 9]);
  out.push(Array.from(bytes).join(","), [...bytes].join(","));
  out.push((function () { return Array.from(arguments).join(",") + "|" + [...arguments].join(",") })(1, 2, 3));
  const like = { length: 2, 0: "x", 1: "y" };
  let spread = "ok";
  try { [...like]; } catch (e) { spread = e.name; }
  out.push(Array.from(like).join(","), spread);
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("plain sources"),
            concat!(
                "a,😀,b|a,😀,b|a,b,c|a,b,c|0,1,2|0,1,2|a,b,c|a,b,c|",
                "0:a,1:b,2:c|0:a,1:b,2:c|b,c|true|7,8,9|7,8,9|1,2,3|1,2,3|x,y|TypeError"
            )
        );
    }

    #[test]
    fn collected_sources_notice_patched_protocols() {
        let source = r#"
(() => {
  const out = [];
  const list = ["a", "b"];
  const savedIter = Array.prototype[Symbol.iterator];
  Array.prototype[Symbol.iterator] = function* () { yield "z"; };
  out.push(Array.from(list).join(","), [...list].join(","));
  out.push(Array.from(list.values()).join(","), [...list.entries()].length);
  Array.prototype[Symbol.iterator] = savedIter;
  const iterProto = Object.getPrototypeOf([].values());
  const savedNext = iterProto.next;
  iterProto.next = function () { const r = savedNext.call(this); r.value += "!"; return r };
  out.push(Array.from(list.values()).join(","), [...list.values()].join(","));
  iterProto.next = savedNext;
  const savedText = String.prototype[Symbol.iterator];
  String.prototype[Symbol.iterator] = function () { return ["s"][Symbol.iterator]() };
  out.push(Array.from("ab").join(","), [..."ab"].join(","));
  String.prototype[Symbol.iterator] = savedText;
  const bytes = new Uint8Array([1, 2]);
  const taProto = Object.getPrototypeOf(Object.getPrototypeOf(bytes));
  const savedTa = taProto[Symbol.iterator];
  taProto[Symbol.iterator] = function () { return [9][Symbol.iterator]() };
  out.push(Array.from(bytes).join(","), [...bytes].join(","));
  taProto[Symbol.iterator] = savedTa;
  out.push((function () {
    arguments[Symbol.iterator] = function* () { yield "p"; };
    return Array.from(arguments).join(",") + "|" + [...arguments].join(",");
  })(1, 2));
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("patched sources"),
            "z|z|a,b|2|a!,b!|a!,b!|s|s|9|9|p|p"
        );
    }

    #[test]
    fn plain_map_iterators_clone_and_fall_back_to_the_protocol() {
        let source = r#"
(() => {
  const map = new Map([["a", 1], ["b", 2], ["c", 3]]);
  const out = [];
  out.push(Array.from(map.values()).join(","));
  out.push(Array.from(map.keys()).join(","));
  out.push(Array.from(map.entries()).map((p) => p.join(":")).join(","));
  out.push(Array.from(map).map((p) => p.join(":")).join(","));
  out.push([...map.values()].join(","), [...map.keys()].join(","));
  out.push([...map.entries()].map((p) => p.join(":")).join(","));
  out.push([...map].map((p) => p.join(":")).join(","));
  const partial = map.values();
  partial.next();
  out.push(Array.from(partial).join(","), String(partial.next().done));
  const exhausted = map.keys();
  while (!exhausted.next().done) {}
  out.push(Array.from(exhausted).length, [...exhausted].length);
  const holed = new Map([[1, "x"], [2, "y"], [3, "z"]]);
  holed.delete(2);
  out.push(Array.from(holed.keys()).join(","), [...holed.values()].join(","));
  const own = new Map([[1, 2]]);
  own[Symbol.iterator] = function* () { yield [9, 9]; };
  out.push(Array.from(own.values()).join(","));
  out.push(Array.from(own).map((p) => p.join(":")).join(","), [...own].map((p) => p.join(":")).join(","));
  const over = new Map([[1, 2]]).values();
  over.next = function () { return { value: 7, done: true }; };
  out.push(Array.from(over).length);
  class Sub extends Map {}
  out.push(Array.from(new Sub([[1, 2]]).values()).join(","));
  out.push(Array.from(map.values(), (v, i) => v + i).join(","));
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("plain map"),
            concat!(
                "1,2,3|a,b,c|a:1,b:2,c:3|a:1,b:2,c:3|1,2,3|a,b,c|a:1,b:2,c:3|a:1,b:2,c:3|",
                "2,3|true|0|0|1,3|x,z|2|9:9|9:9|0|2|1,3,5"
            )
        );
    }


    use crate::eval_fresh;

    fn check(source: &str, expected: &str) {
        let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, expected, "{source}");
    }

    #[test]
    fn array_from_plain_args_and_midloop_mutations() {
        check(
            r#"
        const out1 = [];
        Array.from({ length: 4 }, function (v, k) {
            out1.push(this.tag + ":" + v + ":" + k + ":" + arguments.length);
        }, { tag: "T" });
        const zero = Array.from({ length: 0 }, () => { throw new Error("no"); }).length;
        const nullProto = Object.assign(Object.create(null), { length: 3 });
        const even = Array.from(nullProto, (_, i) => i * 2).join(",");
        const tagged = Array.from({ length: 3, tag: "x" }, (_, i) => i + 1).join(",");
        [out1.join(","), zero, even, tagged].join("|")
        "#,
            "T:undefined:0:2,T:undefined:1:2,T:undefined:2:2,T:undefined:3:2|0|0,2,4|1,2,3",
        );
        check(
            r#"
        const obj = { length: 4 };
        const a = Array.from(obj, function (v, k) {
            if (k === 1) obj[2] = 99;
            return v;
        });
        const obj2 = { length: 3 };
        const b = Array.from(obj2, function (v, k) {
            if (k === 0) Object.defineProperty(Object.prototype, "1", { value: 77, configurable: true });
            return v;
        });
        delete Object.prototype[1];
        const obj3 = { length: 3 };
        const c = Array.from(obj3, function (v, k) {
            if (k === 0) Object.setPrototypeOf(obj3, { 2: 55 });
            return v;
        });
        const show = (list) => list.map((v) => String(v)).join(",");
        [show(a), show(b), show(c)].join("|")
        "#,
            "undefined,undefined,99,undefined|undefined,77,undefined|undefined,undefined,55",
        );
    }

    #[test]
    fn array_from_subclass_species_setter_proxy_getter_and_errors() {
        check(
            r#"
        class Sub extends Array {}
        const sub = Sub.from({ length: 2 }, (_, i) => i + 10);
        const first = [sub instanceof Sub, sub.join(",")].join(":");

        Object.defineProperty(Array, Symbol.species, {
            get() { throw new Error("species"); },
            configurable: true,
        });
        const second = Array.from({ length: 2 }, (_, i) => i).join(",");

        let setterCalls = 0;
        Object.defineProperty(Array.prototype, "0", {
            set() { setterCalls++; },
            configurable: true,
        });
        const made = Array.from({ length: 2 }, (_, i) => i + 5);
        const third = setterCalls + ":" + made.join(",");
        delete Array.prototype[0];

        const log = [];
        const proxy = new Proxy({ length: 2 }, {
            get(target, key) { log.push(String(key)); return target[key]; },
        });
        const fourth = Array.from(proxy, (v, i) => String(v) + i).join(",");

        const getter = {
            get length() { log.push("lenG"); return 2; },
        };
        const fifth = Array.from(getter, (v, i) => i).join(",");
        const sixth = log.join(",");
        delete Array[Symbol.species];

        [first, second, third, fourth, fifth, sixth].join("|")
        "#,
            "true:10,11|0,1|0:5,6|undefined0,undefined1|0,1|Symbol(Symbol.iterator),length,0,1,lenG",
        );
        check(
            r#"
        Object.prototype[Symbol.iterator] = function* () { yield 10; yield 21; };
        let iter;
        try {
            iter = Array.from({ length: 2 }).join(",");
        } finally {
            delete Object.prototype[Symbol.iterator];
        }
        let nonCallable;
        try {
            Array.from({ length: 2 }, 123);
            nonCallable = "no";
        } catch (e) {
            nonCallable = e.name;
        }
        let thrown;
        try {
            Array.from({ length: 3 }, () => { throw new RangeError("stop"); });
            thrown = "no";
        } catch (e) {
            thrown = e.name + ":" + e.message;
        }
        [iter, nonCallable, thrown].join("|")
        "#,
            "10,21|TypeError|RangeError:stop",
        );
    }
}
