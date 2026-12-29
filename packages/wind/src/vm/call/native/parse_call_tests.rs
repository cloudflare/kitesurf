// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::compare;
use crate::counters::{Event, total};
use crate::{Engine, eval_fresh};

#[test]
fn parse_int_shortcut_matches_v8_and_builtin() {
    let script = r#"(() => {
        const tag = (v) => (Object.is(v, -0) ? "-0" : String(v));
        const err = (f) => { try { return tag(f()); } catch (e) { return e.name; } };
        const order = [];
        return [
            tag(parseInt("42", 10)),
            tag(parseInt(" -12px")),
            tag(parseInt("0x1f", 10)),
            tag(parseInt("0x1f")),
            tag(parseInt("0x1f", 0)),
            tag(parseInt("0X1f", undefined)),
            tag(parseInt("-0x1f")),
            tag(parseInt("9007199254740993")),
            tag(parseInt("9007199254740991")),
            tag(parseInt("-0")),
            tag(parseInt("-000", 10)),
            tag(parseInt(-0)),
            tag(parseInt(-0, 10)),
            tag(parseInt(-0.5)),
            tag(parseInt(0.5)),
            tag(parseInt(-1e-6)),
            tag(parseInt(1e-6)),
            tag(parseInt("")),
            tag(parseInt("   ")),
            tag(parseInt("+")),
            tag(parseInt("-")),
            tag(parseInt("- 12")),
            tag(parseInt("1e3")),
            tag(parseInt(0.0000005)),
            tag(parseInt(1e20)),
            tag(parseInt(1e21)),
            tag(parseInt("-2147483648")),
            tag(parseInt("2147483648")),
            tag(parseInt(-2147483648)),
            tag(parseInt("42", 1)),
            tag(parseInt("42", 37)),
            tag(parseInt("42", 16)),
            tag(parseInt("42", -0)),
            tag(parseInt("42", NaN)),
            tag(parseInt("42", null)),
            tag(parseInt("\t\n\v\f\r \u00a042")),
            tag(parseInt("42\u00a0")),
            tag(parseInt("\u200042")),
            tag(parseInt("0000000000" + "42", 10)),
            tag(parseInt("xx-99yy".slice(2, 5), 10)),
            tag(Number.parseInt(" -12px", 10)),
            err(() => parseInt(Symbol())),
            err(() => parseInt("42", Symbol())),
            tag(parseInt(
                { toString() { order.push("s"); return "42"; } },
                { valueOf() { order.push("r"); return 10; } },
            )),
            order.join(","),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("parseInt"),
        "42|-12|0|31|31|31|-31|9007199254740992|9007199254740991|-0|-0|0|0|-0|0|-0|0|\
         NaN|NaN|NaN|NaN|NaN|1|5|100000000000000000000|1|-2147483648|2147483648|\
         -2147483648|NaN|NaN|66|42|42|42|42|42|42|42|-99|-12|TypeError|TypeError|42|s,r"
    );
    compare(
        r#"const inputs = ["42", " -12px", "0x1f", "-0", "", "9007199254740993",
              "-2147483648", "2147483648", "\u00a042", 0, -0, -0.5, 0.0000005, 1e21,
              NaN, Infinity, undefined, null, Symbol()];
           const radices = [undefined, 0, 10, 16, 1, 37, -0, NaN, null];
           for (const v of inputs) {
               same(parseInt, undefined, undefined, [v]);
               for (const r of radices) same(parseInt, undefined, undefined, [v, r]);
           }"#,
    );
}

#[test]
fn parse_int_u32_fast_path_and_radices_match_v8() {
    let script = r#"(() => {
        const rads = [];
        for (let r = 2; r <= 36; r++) rads.push(parseInt("10", r) === r);
        return [
            rads.every(Boolean),
            parseInt("zz", 36),
            parseInt("101", 2),
            parseInt("0", 0),
            parseInt("9", 10),
            String(parseInt("a", 10)),
            String(parseInt(" ", 10)),
            parseInt("09", 0),
            parseInt("999999999", 10),
            parseInt("1000000000", 10),
            parseInt("2147483647", 10),
            parseInt("2147483648", 10),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("parseInt radices"),
        "true|1295|5|0|9|NaN|NaN|9|999999999|1000000000|2147483647|2147483648",
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        let before = total(Event::BuiltinCall);
        let out = engine
            .eval_script(
                "(function() { let s = 0; \
                 for (let i = 0; i < 16; i++) { \
                   s += parseInt('42', 10) + parseInt('999999999') \
                        + parseInt('7', 10) + parseInt('0x1f') + parseInt('zz', 36); \
                 } return s; })()",
            )
            .expect("shortcut loop");
        assert_eq!(out, "16000021984");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
}

#[test]
fn number_call_shortcut_matches_v8_and_builtin() {
    let script = r#"(() => {
        const tag = (v) => (Object.is(v, -0) ? "-0" : String(v));
        const err = (f) => { try { return tag(f()); } catch (e) { return e.name; } };
        return [
            tag(Number()),
            tag(Number(undefined)),
            tag(Number(null)),
            tag(Number(true)),
            tag(Number(false)),
            tag(Number(-0)),
            tag(Number("")),
            tag(Number("  \u00a0 ")),
            tag(Number("-0")),
            tag(Number(" -000 ")),
            tag(Number("010")),
            tag(Number("0x10")),
            tag(Number("42.5")),
            tag(Number("42px")),
            tag(Number(" 42 3 ")),
            tag(Number("9007199254740993")),
            tag(Number("-2147483648")),
            tag(Number("2147483648")),
            tag(Number(7n)),
            tag(Number({ valueOf() { return 9; } })),
            err(() => Number(Symbol())),
            typeof new Number("42"),
            tag(new Number("42").valueOf()),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("Number"),
        "0|NaN|0|1|0|-0|0|0|-0|-0|10|16|42.5|NaN|NaN|9007199254740992|-2147483648|\
         2147483648|7|9|TypeError|object|42"
    );
    compare(
        r#"same(Number, undefined, undefined, []);
           for (const v of [undefined, null, true, false, 0, -0, 42, NaN, "", "  ",
               "-0", " -42 ", "010", "0x10", "42.5", "42px", "9007199254740993",
               7n, Symbol(), { valueOf: () => 3 }])
               same(Number, undefined, undefined, [v]);"#,
    );
}

#[test]
fn object_to_string_shortcut_matches_v8() {
    let script = r#"(() => {
        const err = (f) => { try { return String(f()); } catch (e) { return e.name; } };
        const ts = Object.prototype.toString;
        class Box {}
        class SubErr extends Error {}
        const seen = [];
        const rev = Proxy.revocable([], {});
        rev.revoke();
        const boolBefore = ts.call(true);
        let boolCustom, boolAfter;
        Boolean.prototype[Symbol.toStringTag] = "Custom";
        try {
            boolCustom = ts.call(true);
        } finally {
            delete Boolean.prototype[Symbol.toStringTag];
        }
        boolAfter = ts.call(true);
        return [
            ts.call(undefined),
            ts.call(null),
            ts.call("a"),
            ts.call(42),
            boolBefore,
            boolCustom,
            boolAfter,
            ts.call(Symbol()),
            ts.call(1n),
            ts.call({}),
            ts.call(Object.create(null)),
            ts.call([]),
            ts.call(() => {}),
            ts.call(Math.max),
            ts.call(/a/),
            ts.call(new Date(0)),
            ts.call(new Error("e")),
            ts.call(new TypeError("t")),
            ts.call(new Map()),
            ts.call(new Set()),
            ts.call((function () { return arguments; })()),
            ts.call(new String("a")),
            ts.call(new Number(1)),
            ts.call(new Boolean(true)),
            ts.call(new Box()),
            ts.call(new SubErr("s")),
            ts.call({ [Symbol.toStringTag]: "Tag" }),
            ts.call({ [Symbol.toStringTag]: 9 }),
            ts.call({ get [Symbol.toStringTag]() { seen.push("g"); return "Get"; } }),
            seen.join(","),
            ts.call({ [Symbol.toStringTag]: "a".repeat(35) }),
            ts.call({ [Symbol.toStringTag]: "caf\u00e9" }),
            ts.call(new Proxy([], {})),
            err(() => ts.call(rev.proxy)),
            String(ts.call({}) === "[object Object]"),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("Object.prototype.toString"),
        "[object Undefined]|[object Null]|[object String]|[object Number]|[object Boolean]|\
         [object Custom]|[object Boolean]|[object Symbol]|[object BigInt]|[object Object]|\
         [object Object]|[object Array]|[object Function]|[object Function]|[object RegExp]|\
         [object Date]|[object Error]|[object Error]|[object Map]|[object Set]|\
         [object Arguments]|[object String]|[object Number]|[object Boolean]|[object Object]|\
         [object Error]|[object Tag]|[object Object]|[object Get]|g|\
         [object aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa]|[object café]|[object Array]|TypeError|true"
    );
}

#[test]
fn native_call_unwrapping_handles_receivers_proxies_and_mutations() {
    let script = r#"(() => {
        const err = (f) => { try { return String(f()); } catch (e) { return e.name; } };
        const h = Object.prototype.hasOwnProperty;
        const o = { a: 1, undefined: 2 };
        const log = [];
        const callHot = (fn, self, k) => fn.call(self, k);
        const warm = callHot(h, o, "a");
        const po = new Proxy({ a: 1 }, {
            getOwnPropertyDescriptor(t, k) {
                log.push("d:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
        });
        const ph = new Proxy(h, {
            apply(t, self, args) {
                log.push("apply");
                return Reflect.apply(t, self, args);
            },
        });
        let patched, restored;
        const origCall = Function.prototype.call;
        Function.prototype.call = function (self, ...args) {
            log.push("patched");
            return Reflect.apply(this, self, args);
        };
        try {
            patched = callHot(h, o, "a");
        } finally {
            Function.prototype.call = origCall;
        }
        restored = callHot(h, o, "a");
        return [
            String(warm),
            String(h.call(o, "b")),
            String(h.call(o)),
            err(() => h.call()),
            err(() => h.call(undefined, "a")),
            err(() => h.call(null, "a")),
            String(h.call("abc", "0")),
            String(h.call("abc", "3")),
            String(h.call(42, "a")),
            String(h.call(po, "a")),
            String(ph.call(o, "a")),
            String(h.call.call(h, o, "a")),
            String(patched),
            String(restored),
            String(parseInt.call(null, "42", 10)),
            Array.prototype.slice.call([10, 20, 30, 40], 1, 3).join(","),
            String(Math.max.call(null, 1, 9, 3, 5)),
            String(Object.prototype.hasOwnProperty.call(
                { a: 1 },
                { toString() { return "a"; } },
            )),
            log.join(","),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("native call"),
        "true|false|true|TypeError|TypeError|TypeError|true|false|false|true|true|true|\
         true|true|42|20,30|9|true|patched,d:a,apply"
    );
}

#[test]
fn object_to_string_proxy_nullish_and_tag_edge_cases() {
    let script = r#"(() => {
        const err = (f) => { try { return String(f()); } catch (e) { return e.name; } };
        const ts = Object.prototype.toString;
        const pLog = [];
        const pPlain = new Proxy({}, {
            get(t, k, r) {
                if (k === Symbol.toStringTag) { pLog.push("tag"); return "Proxied"; }
                return Reflect.get(t, k, r);
            },
        });
        const pNonStr = new Proxy([], {
            get(t, k, r) {
                if (k === Symbol.toStringTag) { pLog.push("nonstr"); return 123; }
                return Reflect.get(t, k, r);
            },
        });
        const pThrow = new Proxy({}, {
            get(t, k) {
                if (k === Symbol.toStringTag) throw new RangeError("ptag");
                return Reflect.get(t, k);
            },
        });
        const pFn = new Proxy(() => {}, {});
        const pProto = Object.create(new Proxy({}, {
            get(t, k) {
                if (k === Symbol.toStringTag) { pLog.push("proto"); return "FromProxyProto"; }
                return undefined;
            },
        }));
        const revObj = Proxy.revocable({}, {});
        revObj.revoke();
        const gLog = [];
        const protoGetter = {
            get [Symbol.toStringTag]() { gLog.push("inh:" + this.k); return "InheritedGet"; },
        };
        const inhObj = Object.create(protoGetter);
        inhObj.k = "v";
        const getterNonStr = {
            get [Symbol.toStringTag]() { gLog.push("ns"); return 42; },
        };
        const getterThrow = {
            get [Symbol.toStringTag]() { gLog.push("th"); throw new RangeError("gtag"); },
        };
        const arrNonStr = [];
        arrNonStr[Symbol.toStringTag] = null;
        const dateNonStr = new Date(0);
        dateNonStr[Symbol.toStringTag] = false;
        let numGetterRes, boolNonStrRes;
        Object.defineProperty(Number.prototype, Symbol.toStringTag, {
            configurable: true,
            get() { gLog.push("num:" + typeof this); return "NumGet"; },
        });
        try {
            numGetterRes = ts.call(7);
        } finally {
            delete Number.prototype[Symbol.toStringTag];
        }
        Boolean.prototype[Symbol.toStringTag] = 42;
        try {
            boolNonStrRes = ts.call(true);
        } finally {
            delete Boolean.prototype[Symbol.toStringTag];
        }
        return [
            ts.call(),
            ts.call(undefined),
            ts.call(null),
            ts.call(pPlain),
            ts.call(pNonStr),
            err(() => ts.call(pThrow)),
            ts.call(pFn),
            ts.call(pProto),
            err(() => ts.call(revObj.proxy)),
            pLog.join(","),
            ts.call(inhObj),
            ts.call(getterNonStr),
            err(() => ts.call(getterThrow)),
            ts.call(arrNonStr),
            ts.call(dateNonStr),
            ts.call({ [Symbol.toStringTag]: "" }),
            ts.call({ [Symbol.toStringTag]: "X" }),
            numGetterRes,
            boolNonStrRes,
            gLog.join(","),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("toString edge cases"),
        "[object Undefined]|[object Undefined]|[object Null]|[object Proxied]|[object Array]|\
         RangeError|[object Function]|[object FromProxyProto]|TypeError|tag,nonstr,proto|\
         [object InheritedGet]|[object Object]|RangeError|[object Array]|[object Date]|\
         [object ]|[object X]|[object NumGet]|[object Boolean]|num:object,inh:v,ns,th"
    );
    compare(
        r#"const ts = Object.prototype.toString;
           const rev = Proxy.revocable({}, {});
           rev.revoke();
           const proxyTag = new Proxy({}, {
               get(t, k, r) {
                   return k === Symbol.toStringTag ? "P" : Reflect.get(t, k, r);
               },
           });
           const cases = [undefined, null, 7, "x", true, {}, [], new Date(0),
               proxyTag, new Proxy([], {}), rev.proxy,
               { [Symbol.toStringTag]: 9 },
               { get [Symbol.toStringTag]() { return "G"; } },
               { get [Symbol.toStringTag]() { return 0; } }];
           for (const v of cases) same(ts, v, v, []);"#,
    );
}

#[test]
fn call_chain_mutation_and_radix_throw_edge_cases() {
    let script = r#"(() => {
        const err = (f) => { try { return String(f()); } catch (e) { return e.name; } };
        const ts = Object.prototype.toString;
        const h = Object.prototype.hasOwnProperty;
        const o = { a: 1 };
        const origCall = Function.prototype.call;
        let nativePatchRes, ownPatchRes;
        Function.prototype.call = ts;
        try {
            nativePatchRes = h.call(o, "a");
        } finally {
            Function.prototype.call = origCall;
        }
        h.call = () => "own-call";
        try {
            ownPatchRes = h.call(o, "a");
        } finally {
            delete h.call;
        }
        const rLog = [];
        const badRadix = { valueOf() { rLog.push("v"); throw new RangeError("bad radix"); } };
        const badRadixStr = {
            valueOf: null,
            toString() { rLog.push("ts"); throw new URIError("bad radix str"); },
        };
        const firstThenBadRadix = () => parseInt(
            { toString() { rLog.push("f1"); return "42"; } },
            { valueOf() { rLog.push("r1"); throw new RangeError("radix boom"); } },
        );
        const badFirstBeforeRadix = () => parseInt(
            { toString() { rLog.push("f2"); throw new SyntaxError("first boom"); } },
            { valueOf() { rLog.push("r2"); throw new RangeError("radix boom"); } },
        );
        return [
            nativePatchRes,
            ownPatchRes,
            Function.prototype.call.call(ts, []),
            Function.prototype.call.call(ts, null),
            Function.prototype.call.call(ts),
            Function.prototype.call.call.call(Function.prototype.call, parseInt, null, "42", 10),
            parseInt.call.call(parseInt, null, "0x10"),
            h.call.call(h, { undefined: 1 }),
            err(() => h.call.call(h)),
            err(() => parseInt("42", badRadix)),
            err(() => parseInt(42, badRadix)),
            err(() => parseInt("", badRadix)),
            err(() => parseInt("42", badRadixStr)),
            err(firstThenBadRadix),
            err(badFirstBeforeRadix),
            rLog.join(","),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("call and radix edge cases"),
        "[object Function]|own-call|[object Array]|[object Null]|[object Undefined]|42|16|true|\
         TypeError|RangeError|RangeError|RangeError|URIError|RangeError|SyntaxError|\
         v,v,v,ts,f1,r1,f2"
    );
    compare(
        r#"const badRadix = { valueOf() { throw new RangeError("bad"); } };
           same(parseInt, undefined, undefined, ["42", badRadix]);
           same(parseInt, undefined, undefined, [42, badRadix]);
           same(parseInt, undefined, undefined, ["", badRadix]);"#,
    );
}

#[test]
fn object_to_string_fast_path_and_invalidations() {
    let script = r#"(() => {
        const ts = Object.prototype.toString;
        const err = (f) => { try { return f(); } catch (e) { return e.name; } };
        const dict = {};
        for (let i = 0; i < 25; i++) dict["k" + i] = i;
        const nullProto = Object.create(null);
        nullProto.a = 1;
        const sloppyArgs = (function () { return arguments; })(1, 2);
        const mappedArgs = (function (a) { a = 9; return arguments; })(1);
        const strictArgs = (function () { "use strict"; return arguments; })(1);
        const asyncFn = async function () {};
        const genFn = function* () {};
        const retaggedAsync = async function () {};
        Object.setPrototypeOf(retaggedAsync, Function.prototype);
        const dynTag = { a: 1, [Symbol.toStringTag]: "Dyn" };
        const dictTag = {};
        for (let i = 0; i < 20; i++) dictTag["p" + i] = i;
        dictTag[Symbol.toStringTag] = "DictT";
        const throwTag = { get [Symbol.toStringTag]() { throw new RangeError("boom"); } };
        const prox = new Proxy({}, {
            get(t, k) { return k === Symbol.toStringTag ? "Prox" : t[k]; },
        });
        const res = [
          ts.call(undefined), ts.call(null), ts.call("x"), ts.call(42), ts.call(true),
          ts.call(Symbol("s")), ts.call(1n), ts.call({}), ts.call({ a: 1, b: 2 }),
          ts.call(nullProto), ts.call(dict), ts.call(/abc/g), ts.call([1, 2]),
          ts.call(function () {}), ts.call(parseInt), ts.call((function () {}).bind(null)),
          ts.call(asyncFn), ts.call(genFn), ts.call(retaggedAsync), ts.call(new Date(0)),
          ts.call(new Error("e")), ts.call(sloppyArgs), ts.call(mappedArgs), ts.call(strictArgs),
          ts.call(new Number(1)), ts.call(new String("s")), ts.call(new Boolean(false)),
          ts.call(dynTag), ts.call(dictTag), err(() => ts.call(throwTag)), ts.call(prox),
        ];
        Object.prototype[Symbol.toStringTag] = "AllObj";
        res.push(ts.call({}), ts.call(/a/), ts.call([1]), ts.call("s"), ts.call(nullProto));
        delete Object.prototype[Symbol.toStringTag];
        res.push(ts.call({}), ts.call(/a/), ts.call([1]), ts.call("s"));
        Array.prototype[Symbol.toStringTag] = "MyArr";
        res.push(ts.call([1]), ts.call({}));
        delete Array.prototype[Symbol.toStringTag];
        res.push(ts.call([1]));
        return res.join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("Object.prototype.toString"),
        "[object Undefined]|[object Null]|[object String]|[object Number]|[object Boolean]|\
         [object Symbol]|[object BigInt]|[object Object]|[object Object]|[object Object]|\
         [object Object]|[object RegExp]|[object Array]|[object Function]|[object Function]|\
         [object Function]|[object AsyncFunction]|[object GeneratorFunction]|[object Function]|\
         [object Date]|[object Error]|[object Arguments]|[object Arguments]|[object Arguments]|\
         [object Number]|[object String]|[object Boolean]|[object Dyn]|[object DictT]|RangeError|\
         [object Prox]|[object AllObj]|[object AllObj]|[object AllObj]|[object AllObj]|\
         [object Object]|[object Object]|[object RegExp]|[object Array]|[object String]|\
         [object MyArr]|[object Object]|[object Array]"
    );
    let mut engine = crate::Engine::new().expect("engine");
    let first = engine
        .eval_script(
            "Object.prototype.toString.call({}) + \"|\" + Object.prototype.toString.call(/a/)",
        )
        .expect("first");
    assert_eq!(first, "[object Object]|[object RegExp]");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let pressure = "var tmp = []; for (var i = 0; i < 200; i++) tmp.push(\"s\" + i); tmp.length";
    assert_eq!(engine.eval_script(pressure).expect("pressure"), "200");
    let again = engine
        .eval_script(
            "Object.prototype.toString.call({}) + \"|\" + Object.prototype.toString.call(/a/)",
        )
        .expect("after gc");
    assert_eq!(again, "[object Object]|[object RegExp]");
}

#[test]
fn multi_arg_function_call_fast_path_and_guards() {
    let locals: String = (0..300)
        .map(|n| format!("v{n} = {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let script = format!(
        r#"(() => {{
            const err = (f) => {{ try {{ return String(f()); }} catch (e) {{ return e.name; }} }};
            const box = {{ v: 7 }};
            function sloppy3(a, b, c) {{
                const self = this === globalThis ? "g" : typeof this;
                const v = this === globalThis ? "" : ":" + this.v;
                return self + v + ":" + (a + b + (c || 0)) + ":" + arguments.length;
            }}
            function strict3(a, b, c) {{
                "use strict";
                return String(this) + ":" + (a + b + (c || 0)) + ":" + arguments.length;
            }}
            function sum8(a, b, c, d, e, f, g, h) {{
                return this.v + a + b + c + d + e + f + g + (h || 0);
            }}
            const bound = (function (a, b, c, d) {{
                return this.tag + ":" + (a + b + c + d) + ":" + arguments.length;
            }}).bind({{ tag: "B" }}, 6);
            class C {{}}
            function* gen(a, b, c) {{ yield this.v + a + b + c; }}
            function rec(a, b, c, d) {{ return rec.call(null, a, b, c, d); }}
            function add(a, b, c) {{ return this.v + a + b + c; }}
            function wide() {{
                let {locals};
                let r;
                for (let i = 0; i < 3; i++) r = add.call(box, 1, 2, v299);
                return [r, v298, v299].join();
            }}
            return [
                sloppy3.call(box, 1, 2),
                sloppy3.call(box, 1, 2, 3),
                sloppy3.call(null, 1, 2, 3),
                sloppy3.call(undefined, 1, 2, 3),
                sloppy3.call(5, 1, 2, 3),
                strict3.call("S", 1, 2, 3),
                strict3.call(null, 1, 2, 3),
                strict3.call(undefined, 1, 2, 3),
                sum8.call(box, 1, 2, 3, 4, 5, 6, 7),
                sum8.call(box, 1, 2, 3, 4, 5, 6, 7, 8),
                bound.call("ignored", 2, 3, 4),
                err(() => C.call(box, 1, 2, 3)),
                gen.call(box, 1, 2, 3).next().value,
                err(() => Function.prototype.call.call(42, box, 1, 2, 3)),
                err(() => rec(1, 1, 2, 3)),
                wide(),
            ].join("|");
        }})()"#
    );
    assert_eq!(
        eval_fresh(&script).expect("multi arg call"),
        "object:7:3:2|object:7:6:3|g:6:3|g:6:3|object:undefined:6:3|S:6:3|\
         null:6:3|undefined:6:3|35|43|B:15:4|TypeError|13|TypeError|RangeError|309,298,299"
    );
}

#[test]
fn push_many_shortcut_and_fallbacks() {
    let script = r#"(() => {
      const empty = [];
      const r1 = empty.push(1, 2);
      const r2 = empty.push(3, 4, 5);
      const mixed = [1];
      const r3 = mixed.push("a", { x: 1 }, true, 2.5);
      const f64 = [1.5];
      const r4 = f64.push(2.5, 3.5);
      const r0 = empty.push();
      const obj = { length: 1, 0: "z" };
      const ro = Array.prototype.push.call(obj, "a", "b");
      class Sub extends Array {}
      const sub = new Sub();
      const rs = sub.push(7, 8);
      let frozenErr = "";
      try { Object.freeze([1]).push(2, 3); } catch (e) { frozenErr = e.name; }
      const sparse = [];
      sparse[2000000] = 1;
      const rsp = sparse.push(9, 10);
      const log = [];
      const pa = [10, 20];
      Object.defineProperty(Array.prototype, 2, {
        configurable: true,
        set(v) { log.push("set:" + v); }
      });
      let rproto = -1;
      try {
        rproto = pa.push(30, 40);
      } finally {
        delete Array.prototype[2];
      }
      return [
        r1, r2, empty.join(","),
        r3, mixed.length, mixed[1], mixed[2].x, mixed[4],
        r4, f64.join(","),
        r0,
        ro, obj[1], obj[2], obj.length,
        rs, sub.join(","),
        frozenErr,
        rsp, sparse[2000001], sparse[2000002],
        rproto, log.join(","), (2 in pa), pa[3]
      ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("push many"),
        "2|5|1,2,3,4,5|5|5|a|1|2.5|3|1.5,2.5,3.5|5|3|a|b|3|2|7,8|\
         TypeError|2000003|9|10|4|set:30|false|40"
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("var a = [], b = [1], c = [1.5];")
            .expect("setup");
        engine
            .eval_script("a.push(0); a.pop();")
            .expect("warm elements");
        let before = total(Event::BuiltinCall);
        let result = engine
            .eval_script(
                "b[1] = 0; b.pop(); \
                 for (var i = 0; i < 6; i++) { \
                 a.push(i, i + 1); b.push('x', i, true); \
                 c.push(i + 0.5, i + 1.5); } \
                 a.length + '|' + b.length + '|' + c.length",
            )
            .expect("push many");
        assert_eq!(result, "12|19|13");
        assert_eq!(total(Event::BuiltinCall), before);
    }
}

#[test]
fn weak_set_has_shortcut_and_fallbacks() {
    let script = r#"(() => {
      const ws = new WeakSet();
      const k1 = {}, k2 = {}, s1 = Symbol("local"), s2 = Symbol.for("reg");
      ws.add(k1);
      ws.add(s1);
      let badRecv = "";
      try { WeakSet.prototype.has.call({}, k1); } catch (e) { badRecv = e.name; }
      return [
        ws.has(k1), ws.has(k2), ws.has(1), ws.has("a"), ws.has(null),
        ws.has(undefined), ws.has(s1), ws.has(s2), badRecv
      ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("weak set has"),
        "true|false|false|false|false|false|true|false|TypeError"
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("var ws = new WeakSet(), k1 = {}, k2 = {}; ws.add(k1);")
            .expect("setup");
        let before = total(Event::BuiltinCall);
        let result = engine
            .eval_script(
                "var hits = 0; for (var i = 0; i < 8; i++) { \
                 if (ws.has(k1)) hits++; if (ws.has(k2)) hits += 100; } hits",
            )
            .expect("weak set has");
        assert_eq!(result, "8");
        assert_eq!(total(Event::BuiltinCall), before);
    }
}

#[test]
fn pop_join_and_call_native_slow_paths() {
    let script = r#"(() => {
      const a0 = [];
      const p0 = a0.pop();
      const a1 = [10];
      const p1 = a1.pop();
      const a2 = [1, 2, 3];
      const p2 = a2.pop();
      const a3 = [1.5, 2.5];
      const p3 = a3.pop();
      const a4 = [{ v: 9 }];
      const p4 = a4.pop().v;
      const a5 = ["x", "y"];
      const p5 = a5.pop();
      const hole = [1, ,];
      Object.prototype[1] = 77;
      let ph;
      try { ph = hole.pop(); } finally { delete Object.prototype[1]; }
      let popErr = "";
      try { Object.freeze([1]).pop(); } catch (e) { popErr = e.name; }
      const sep = { toString() { return ":"; } };
      const j1 = [].join(",");
      const j2 = [1, "a", 2].join(sep);
      const j3 = Array.from({ length: 70 }, (_, i) => i).join(",").length;
      const ao0 = Array.of().length;
      const ao2 = Array.of(4, 5).join(",");
      const ao4 = Array.of(1, 2, 3, 4).join(",");
      const ao6 = Array.of(1, 2, 3, 4, 5, 6).join(",");
      let slowErr = "";
      try { Object.getOwnPropertyNames(null); } catch (e) { slowErr = e.name; }
      return [
        p0, p1, a1.length, p2, a2.length, p3, p4, a4.length, p5, ph,
        popErr, j1, j2, j3, ao0, ao2, ao4, ao6, slowErr
      ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("pop join native slow"),
        "|10|0|3|2|2.5|9|0|y|77|TypeError||1:a:2|199|0|4,5|1,2,3,4|\
         1,2,3,4,5,6|TypeError"
    );
}

#[test]
fn shortcut_hint_dispatch_and_forward_call_fallbacks() {
    let script = r#"(() => {
      const o = { a: 1, b: 2 };
      const empty = {};
      const h = Object.prototype.hasOwnProperty;
      const k = {};
      const wm = new WeakMap([[k, 42]]);
      const m = new Map();
      let sum = 0;
      for (let i = 0; i < 6; i++) {
        m.set(i % 3, i);
        sum += m.get(i % 3);
        sum += wm.get(k);
        sum += "hello".charCodeAt(i % 5);
        sum += "a,b,c".split(",").length;
        sum += Object.keys(o).length + Object.keys(empty).length;
        if (h.call(o, "a")) sum += 1;
        if (o.hasOwnProperty("b")) sum += 1;
        if (Date.now() >= 0) sum += 1;
      }
      const zero = "a,b".split(",", 0).length;
      const two = "a,b,c".split(",", 2).join("-");
      const tag = Object.prototype.toString.call();
      const each = Array.prototype.forEach.call([10, 20], (v) => { sum += v; }) === undefined;
      let weakErr = "";
      try { WeakMap.prototype.get.call({}, k); } catch (e) { weakErr = e.name; }
      let nullErr = "";
      try { h.call(null, "a"); } catch (e) { nullErr = e.name; }
      let badErr = "";
      const bad = { m: 7 };
      try { bad.m(); } catch (e) { badErr = e.name; }
      const override = { hasOwnProperty() { return 99; } }.hasOwnProperty("x");
      const proxy = new Proxy(function (x) { return x + 1; }, {
        apply(t, th, a) { return t(a[0]) * 2; }
      });
      return [sum, zero, two, tag, each, weakErr, nullErr, badErr, override, proxy(5)]
        .join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("shortcut hint dispatch"),
        "981|0|a-b|[object Undefined]|true|TypeError|TypeError|TypeError|99|12"
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var o = { a: 1, b: 2 }, empty = {}, h = Object.prototype.hasOwnProperty,
                 k = {}, wm = new WeakMap([[k, 42]]), m = new Map(),
                 t = \"hello\", s = \"a,b,c\";
                 function spin(n) {
                   var sum = 0;
                   for (var i = 0; i < n; i++) {
                     m.set(i % 3, i);
                     sum += m.get(i % 3);
                     sum += wm.get(k);
                     sum += t.charCodeAt(i % 5);
                     sum += s.split(\",\").length;
                     sum += Object.keys(o).length + Object.keys(empty).length;
                     if (h.call(o, \"a\")) sum += 1;
                     if (o.hasOwnProperty(\"b\")) sum += 1;
                     if (Date.now() >= 0) sum += 1;
                   }
                   return sum;
                 }",
            )
            .expect("setup");
        engine.eval_script("spin(4)").expect("warm");
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(8)").expect("spin"), "1273");
        assert_eq!(total(Event::BuiltinCall), before);
    }
}

#[test]
fn fn_call_multi_arg_apply_and_bound_methods_in_loop() {
    let script = r#"(() => {
        const box = { base: 100 };
        function sum(a, b, c, d, e, f, g, h, i) {
            const base = this && this.base ? this.base : 0;
            return base + (a || 0) + (b || 0) + (c || 0) + (d || 0)
                + (e || 0) + (f || 0) + (g || 0) + (h || 0) + (i || 0);
        }
        function strictThis(a, b) {
            "use strict";
            return [this === null, a, b].join(",");
        }
        function sloppyPrim() {
            return typeof this + ":" + this;
        }
        const hasOwnProperty = Object.prototype.hasOwnProperty;
        const bf = (function (a, b) {
            return this.base + a + b;
        }).bind({ base: 100 }, 7);
        const arr9 = [1, 2, 3, 4, 5, 6, 7, 8, 9];
        const arrayLike = { length: 2, 0: 3, 1: 4 };
        const sparse = [1, , 3];
        const obj = {
            base: 999,
            b0: (function (a) { return this.base + a; }).bind(box),
            b1: (function (a, b) { return this.base + a + b; }).bind(box, 10),
            b2: (function (a, b, c) {
                return this.base + a + b + c;
            }).bind(box, 10, 20),
            bn: (function (a) { return this === box && a === "x"; }).bind(box),
        };
        let loop = 0;
        for (let i = 0; i < 4; i++) {
            loop += sum.call(box, 1, 2, 3) + sum.apply(box, [4, 5]) + obj.b0(6);
        }
        return [
            sum.call(),
            sum.call(box),
            sum.call(box, 1),
            sum.call(box, 1, 2),
            sum.call(box, 1, 2, 3),
            sum.call(box, 1, 2, 3, 4, 5, 6, 7),
            sum.call(box, 1, 2, 3, 4, 5, 6, 7, 8),
            strictThis.call(null, 2, 3),
            sloppyPrim.call(5),
            hasOwnProperty.call({ a: 1 }, "a"),
            bf.call({ base: 999 }, 8),
            sum.apply(),
            sum.apply(box),
            sum.apply(box, null),
            sum.apply(box, undefined),
            sum.apply(box, []),
            sum.apply(box, [1]),
            sum.apply(box, [1, 2]),
            sum.apply(box, [1, 2, 3, 4]),
            sum.apply(box, [1.5, 2.5]),
            sum.apply(box, arr9),
            sum.apply(box, arrayLike),
            sum.apply(box, sparse),
            Math.max.apply(null, [3, 9, 2]),
            obj.b0(5),
            obj.b1(5),
            obj.b2(5),
            obj.bn("x"),
            loop,
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("call apply bound"),
        "0|100|101|103|106|128|136|true,2,3|object:5|true|115|0|100|100|100|100|\
         101|103|110|104|145|107|104|9|105|115|135|true|1284"
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var box = { base: 100 };
                 function add3(a, b, c) { return this.base + a + b + (c || 0); }
                 var obj = { base: 999, b0: add3.bind(box) };
                 function spin(n) {
                     var s = 0;
                     for (var i = 0; i < n; i++) {
                         s += add3.call(box, 1, 2, 3)
                             + add3.apply(box, [4, 5]) + obj.b0(6, 7);
                     }
                     return s;
                 }",
            )
            .expect("setup");
        engine.eval_script("spin(4)").expect("warm");
        let before = total(Event::SlowCall);
        assert_eq!(engine.eval_script("spin(8)").expect("spin"), "2624");
        assert_eq!(total(Event::SlowCall), before);
    }
}

#[test]
fn bigint_call_shortcut_matches_v8_and_skips_builtin_call() {
    let script = r#"(() => {
        const err = (f) => {
            try { const v = f(); return typeof v + ":" + String(v); }
            catch (e) { return e.name; }
        };
        return [
            err(() => BigInt(0)), err(() => BigInt(-0)),
            err(() => BigInt(1)), err(() => BigInt(-1)),
            err(() => BigInt(255)), err(() => BigInt(2147483647)),
            err(() => BigInt(-2147483648)), err(() => BigInt(2147483648)),
            err(() => BigInt(42n)), err(() => BigInt(-99999999999999999999n)),
            err(() => BigInt(true)), err(() => BigInt(false)),
            err(() => BigInt("123")), err(() => BigInt("0xff")),
            err(() => BigInt({ valueOf() { return 7; } })), err(() => BigInt(1, 2)),
            err(() => BigInt()), err(() => BigInt(undefined)),
            err(() => BigInt(null)), err(() => BigInt(1.5)),
            err(() => BigInt(NaN)), err(() => BigInt(Infinity)),
            err(() => BigInt(Symbol())), err(() => new BigInt(1)),
            err(() => BigInt.call(null, 42)),
        ].join("|");
    })()"#;
    assert_eq!(
        eval_fresh(script).expect("BigInt"),
        "bigint:0|bigint:0|bigint:1|bigint:-1|bigint:255|bigint:2147483647|\
         bigint:-2147483648|bigint:2147483648|bigint:42|bigint:-99999999999999999999|\
         bigint:1|bigint:0|bigint:123|bigint:255|bigint:7|bigint:1|TypeError|TypeError|\
         TypeError|RangeError|RangeError|RangeError|TypeError|TypeError|bigint:42"
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "function spin(n) { let s = 0n; for (let i = 0; i < n; i++) \
                 s += BigInt(i) + BigInt(true) + BigInt(1n); return s === 44n; }",
            )
            .expect("setup");
        assert_eq!(engine.eval_script("spin(4)").expect("warm"), "false");
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(8)").expect("spin"), "true");
        assert_eq!(total(Event::BuiltinCall), before);
    }
}
