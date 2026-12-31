// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An object like `document.all`: scripts take it for `undefined`, except in strict comparisons.

use alloc::format;

use crate::Engine;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::Value;

use super::Vm;

fn return_null(
    _: &mut Vm,
    _: &mut dyn HostHooks<Vm>,
    _: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

fn check(cases: &[(&str, &str)]) {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("all");
    let function = vm.register_native(atom, return_null);
    let id = function.as_object().expect("function");
    vm.declare_global(atom, Value::undetectable_object(id), true);
    for (source, expected) in cases {
        let source = format!("(() => {{ {source} }})()");
        let actual = engine.eval_script(&source);
        let actual = actual.unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, *expected, "{source}");
    }
}

#[test]
fn conversions_and_loose_comparisons_take_it_for_undefined() {
    check(&[
        ("return typeof all", "undefined"),
        ("const x = all; return typeof x === 'undefined'", "true"),
        (
            "return [!all, !!all, all ? 1 : 2, all || 3].join()",
            "true,false,2,3",
        ),
        ("return (all && 1) === all", "true"),
        (
            "return [all == null, null == all, all == undefined, all == all, all != null].join()",
            "true,true,true,true,false",
        ),
        (
            "return [all == 0, all == '', all == false, all == {}].join()",
            "false,false,false,false",
        ),
        (
            "const f = (x) => { if (x == null) return 1; return 2 }; return [f(all), f({}), f()].join()",
            "1,2,1",
        ),
        (
            "const f = (x) => { if (x) return 1; return 2 }; return [f(all), f({}), f(Symbol())].join()",
            "2,1,1",
        ),
        ("return [all, {}, 1].filter((x) => x).length", "2"),
        ("return [1, 2].filter(() => all).length", "0"),
    ]);
}

#[test]
fn strict_comparisons_and_defaults_tell_it_from_undefined() {
    check(&[
        (
            "return [all === undefined, null === all, all === all, all !== undefined].join()",
            "false,false,true,true",
        ),
        (
            "return [Object.is(all, undefined), Object.is(all, all)].join()",
            "false,true",
        ),
        (
            "return [[undefined].indexOf(all), [all].includes(all)].join()",
            "-1,true",
        ),
        (
            "switch (all) { case undefined: return 1; case null: return 2; case all: return 3 }",
            "3",
        ),
        ("return (all ?? 1) === all", "true"),
        ("return ((x = 1) => x)(all) === all", "true"),
        (
            "const [x = 1] = [all], { y = 1 } = { y: all }; return x === all && y === all",
            "true",
        ),
        (
            "const m = new Map([[all, 1], [undefined, 2]]); return m.get(all)",
            "1",
        ),
    ]);
}

#[test]
fn it_is_still_an_object() {
    check(&[
        ("return all()", "null"),
        (
            "all.mark = 5; return [all.mark, all?.mark, 'mark' in all].join()",
            "5,5,true",
        ),
        (
            "Object.defineProperty(all, Symbol.match, { get() { return this === all && all } }); \
             return ''.match(all)",
            "null",
        ),
        (
            "function P() {} P.prototype = all; class C extends P {} \
             return new C() instanceof C && new C() instanceof P",
            "true",
        ),
        (
            "try { Array.from({ [Symbol.iterator]: all }) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "let closed = 0; const it = { [Symbol.iterator]() { return this }, next: () => ({}), \
                throw: all, return() { closed++; return {} } }; \
             const outer = (function* () { yield* it })(); outer.next(); \
             try { outer.throw('') } catch (e) { return e.name + closed }",
            "TypeError0",
        ),
    ]);
}
