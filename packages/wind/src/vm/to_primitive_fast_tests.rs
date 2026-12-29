// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use crate::error::ErrorKind;
#[cfg(feature = "local-date-parse")]
use crate::host::HostHooks;
#[cfg(feature = "local-date-parse")]
use crate::realm::Realm;
#[cfg(feature = "local-date-parse")]
use crate::vm::Vm;
use crate::{Engine, eval_fresh};

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn mixed_values_match_v8_for_add_template_and_string() {
    let expected = "0|1|-42|4.5|0|NaN|Infinity|-Infinity||two|null|undefined|\
                    true|false||1|1,2,a|[object Object]|[object Object]|10";
    let setup = r#"
        const mixed = [
            0, 1, -42, 4.5, -0, NaN, Infinity, -Infinity, "", "two",
            null, undefined, true, false, [], [1], [1, 2, "a"], {}, { a: 1 }, 10n
        ];
    "#;
    for expr in [
        r#"mixed.map((x) => "" + x).join("|")"#,
        r#"mixed.map((x) => x + "").join("|")"#,
        r#"mixed.map((x) => `${x}`).join("|")"#,
        r#"mixed.map((x) => String(x)).join("|")"#,
    ] {
        assert_eq!(eval(&format!("{setup}{expr}")), expected, "{expr}");
    }
}

#[test]
fn object_bailouts_preserve_hooks_tags_exotics_and_order() {
    let source = r#"
        const out = [];
        try { "" + Object.create(null); out.push("no"); } catch (e) { out.push(e.name); }
        try { "" + Symbol("s"); out.push("no"); } catch (e) { out.push(e.name); }
        const oVal = { valueOf() { return 7; } };
        const oStr = { toString() { return "hi"; } };
        const oPrim = { [Symbol.toPrimitive](h) { return h; } };
        const oTag = { [Symbol.toStringTag]: "Box" };
        function sloppyArgs() { return "" + arguments; }
        function strictArgs() { "use strict"; return "" + arguments; }
        const boxed = Object.setPrototypeOf(new Number(5), Object.prototype);
        const log = [];
        const px = new Proxy({}, {
            get(t, k) {
                log.push(String(k));
                if (k === "toString") return () => "px";
                return undefined;
            }
        });
        const dict = {};
        for (let i = 0; i < 80; i++) dict["k" + i] = i;
        dict.toString = () => "dict";
        const del = { a: 1, toString() { return "x"; } };
        delete del.toString;
        out.push(
            "" + oVal, String(oVal), `${oVal}`, "" + oStr, "" + oPrim, String(oPrim), "" + oTag,
            sloppyArgs(1), strictArgs(1), "" + new Error("e"), "" + new Number(5), "" + boxed,
            "" + px, log.join(","), "" + dict, "" + del
        );
        out.join("|")
    "#;
    assert_eq!(
        eval(source),
        "TypeError|TypeError|7|[object Object]|[object Object]|hi|default|string|[object Box]|\
         [object Arguments]|[object Arguments]|Error: e|5|[object Number]|px|\
         Symbol(Symbol.toPrimitive),valueOf,toString|dict|[object Object]"
    );
}

#[test]
fn array_bailouts_preserve_holes_cycles_own_hooks_and_length() {
    let source = r#"
        const out = [];
        const arr = ["a", , "b"];
        Array.prototype[1] = "P";
        out.push("" + arr);
        delete Array.prototype[1];
        const cyc = [];
        cyc.push(cyc);
        const ownJoin = [1, 2]; ownJoin.join = () => "oj";
        const ownStr = [1, 2]; ownStr.toString = () => "os";
        const ownVal = [1, 2]; ownVal.valueOf = () => 8;
        const ownPrim = [1, 2]; ownPrim[Symbol.toPrimitive] = () => "op";
        const sub = Object.setPrototypeOf([1], { toString() { return "sub"; } });
        const big = Array.from({ length: 70 }, (_, i) => i);
        out.push(
            "" + [[1, [2]], 3], "" + cyc, "" + ownJoin, "" + ownStr,
            "" + ownVal, "" + ownPrim, "" + sub, ("" + big).length
        );
        out.join("|")
    "#;
    assert_eq!(eval(source), "a,P,b|1,2,3||oj|os|8|op|sub|199");
}

#[test]
fn prototype_mutations_invalidate_fast_path_after_warmup() {
    let cases = [
        (
            r#"const o = { a: 1 }, a = [1]; "" + o; "" + a;
               Object.prototype.valueOf = () => 99;
               ("" + o) + "|" + ("" + a) + "|" + String(o)"#,
            "99|99|[object Object]",
        ),
        (
            r#"const o = { a: 1 }; "" + o;
               Object.prototype.toString = () => "obj";
               ("" + o) + "|" + String(o)"#,
            "obj|obj",
        ),
        (
            r#"const o = { a: 1 }; "" + o;
               Object.prototype[Symbol.toStringTag] = "T";
               ("" + o) + "|" + String(o)"#,
            "[object T]|[object T]",
        ),
        (
            r#"const o = { a: 1 }, a = [1]; "" + o; "" + a;
               Object.prototype[Symbol.toPrimitive] = (h) => "p:" + h;
               ("" + o) + "|" + ("" + a) + "|" + String(o)"#,
            "p:default|p:default|p:string",
        ),
        (
            r#"const a = [1, 2]; "" + a;
               Array.prototype.join = () => "J";
               ("" + a) + "|" + String(a)"#,
            "J|J",
        ),
        (
            r#"const a = [1, 2]; "" + a;
               Array.prototype.toString = () => "AS";
               ("" + a) + "|" + String(a)"#,
            "AS|AS",
        ),
        (
            r#"const a = [1, 2]; "" + a;
               Array.prototype.valueOf = () => 77;
               ("" + a) + "|" + String(a)"#,
            "77|1,2",
        ),
        (
            r#"const o = { a: 1 }; "" + o;
               Object.defineProperty(Object.prototype, "valueOf", {
                   get() { return () => 55; }, configurable: true
               }); "" + o"#,
            "55",
        ),
        (
            r#"const a = [1, 2]; "" + a;
               delete Array.prototype.toString;
               Object.setPrototypeOf(Array.prototype, { toString() { return "AP"; } });
               "" + a"#,
            "AP",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn array_coercion_respects_fuel_limit() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var a = []; for (var i = 0; i < 64; i++) a.push(i);")
        .expect("setup");
    engine.realm_mut().vm.reset_fuel(1);
    let error = engine.eval_script("'' + a").expect_err("must exhaust fuel");
    assert_eq!(error.kind, ErrorKind::InternalError);
    assert_eq!(engine.realm().vm.fuel, 0);
}

#[test]
fn date_numeric_coercion_and_default_hint_match_v8() {
    let source = r#"
        (() => {
            const err = (f) => {
                try { f(); return "none"; } catch (e) { return e.name; }
            };
            const z = new Date(0), d = new Date(1000), neg = new Date(-500);
            const max = new Date(8.64e15);
            const inv = new Date(NaN), invU = new Date(undefined);
            const log = [];
            const r1 = d - { valueOf() { log.push("r"); return 3; } };
            const r2 = { valueOf() { log.push("l"); return 20; } } < d;
            const out = [
                +z, +d, +neg, -d, Number(d), d - z, d - 10, 10 - d,
                z < d, d <= d, d > z, d >= max, d * 2, d | 0, d.valueOf(), d.getTime(),
                Date.prototype.valueOf !== Date.prototype.getTime,
                +inv, Number(inv), +invU, inv - z,
                inv < d, inv <= d, inv > d, inv >= d, d < inv,
                typeof (z + 1), typeof (1 + z), ("" + z) === z.toString(),
                String(z) === z.toString(), `${z}` === z.toString(), z == 0,
                z == z.toString(), err(() => Date.prototype.valueOf.call({})),
                err(() => d - Symbol("s")), err(() => d - 1n), r1, r2, log.join(",")
            ];
            return out.join("|");
        })()
    "#;
    let expected = "0|1000|-500|-1000|1000|1000|990|-990|true|true|true|false|2000|1000|\
                    1000|1000|true|NaN|NaN|NaN|NaN|false|false|false|false|false|string|\
                    string|true|true|true|false|true|TypeError|TypeError|TypeError|997|\
                    true|r,l";
    assert_eq!(eval(source), expected);
}

#[cfg(feature = "local-date-parse")]
#[test]
fn date_constructor_fast_paths_and_clipping_match_v8() {
    let source = r#"
        (() => {
            const src = new Date(1234);
            src.valueOf = () => 9999;
            Object.defineProperty(src, Symbol.toPrimitive, { value: () => 8888 });
            class SubDate extends Date {}
            const sub = new SubDate(567);
            const sub2 = Reflect.construct(Date, [890], SubDate);
            const out = [
                new Date(0).getTime(), Object.is(new Date(-0).getTime(), 0),
                new Date(1234.9).getTime(), new Date(-1234.9).getTime(),
                Object.is(new Date(-0.9).getTime(), 0),
                new Date(8.64e15).getTime(), new Date(8.64e15 + 1).getTime(),
                new Date(-8.64e15).getTime(), new Date(-8.64e15 - 1).getTime(),
                new Date(Infinity).getTime(), new Date(-Infinity).getTime(),
                new Date(NaN).getTime(), new Date(undefined).getTime(),
                new Date(null).getTime(),
                new Date("2024-03-15T13:45:30Z").getTime(),
                +src, new Date(src).getTime(), new Date(new Date(NaN)).getTime(),
                new Date(sub).getTime(), sub instanceof SubDate,
                Object.getPrototypeOf(sub) === SubDate.prototype, sub.getTime(),
                sub2 instanceof SubDate,
                Object.getPrototypeOf(sub2) === SubDate.prototype, sub2.getTime(),
                typeof Date()
            ];
            return out.join("|");
        })()
    "#;
    let expected = "0|true|1234|-1234|true|8640000000000000|NaN|-8640000000000000|\
                    NaN|NaN|NaN|NaN|NaN|0|1710510330000|8888|1234|NaN|567|true|true|567|\
                    true|true|890|string";
    assert_eq!(eval(source), expected);

    struct ClockHost {
        now: f64,
    }
    impl HostHooks<Vm> for ClockHost {
        fn now_ms(&self) -> f64 {
            self.now
        }
    }
    let mut realm = Realm::new().expect("realm");
    let mut host = ClockHost { now: 1234.9 };
    let now = realm
        .eval_value("new Date().getTime()", &mut host)
        .expect("now");
    assert_eq!(now.as_i32(), Some(1234));
    let ty = realm
        .eval_value("typeof Date()", &mut host)
        .expect("typeof");
    let id = ty.as_string().expect("string value");
    assert_eq!(realm.vm.heap.strings.to_rust_string_lossy(id), "string");
    host.now = -0.5;
    let neg = realm
        .eval_value("Object.is(new Date().getTime(), 0)", &mut host)
        .expect("negative zero");
    assert_eq!(neg.as_bool(), Some(true));
    host.now = f64::NAN;
    let nan = realm
        .eval_value("Number.isNaN(new Date().getTime())", &mut host)
        .expect("nan");
    assert_eq!(nan.as_bool(), Some(true));
    host.now = 8.64e15 + 1.0;
    let max = realm
        .eval_value("Number.isNaN(new Date().getTime())", &mut host)
        .expect("max");
    assert_eq!(max.as_bool(), Some(true));
}

#[test]
fn date_fast_paths_bail_on_mutations_subclasses_own_hooks_and_other_proto() {
    let source = r#"
        (() => {
            const warm = new Date(1000);
            const warmed = +warm + (warm - new Date(0)) + Number(warm)
                + (warm < new Date(2000) ? 1 : 0);
            const ownVal = new Date(1000);
            ownVal.valueOf = () => 7;
            const ownPrim = new Date(1000);
            Object.defineProperty(ownPrim, Symbol.toPrimitive, {
                value: (h) => h === "number" ? 9 : "s"
            });
            const tagged = new Date(1000);
            tagged.tag = 1;
            const dict = new Date(1000);
            for (let i = 0; i < 70; i++) dict["k" + i] = i;
            dict.valueOf = () => 11;
            class SubDate extends Date {}
            SubDate.prototype.valueOf = () => 42;
            const sub = new SubDate(1000);
            const altProto = Object.create(Date.prototype);
            altProto.valueOf = () => 55;
            const alt = new Date(1000);
            Object.setPrototypeOf(alt, altProto);
            const out = [
                warmed,
                +ownVal, Number(ownVal), ownVal - 0, ownVal < 10, ownVal.valueOf(),
                +ownPrim, Number(ownPrim), ownPrim - 0, ownPrim + 1,
                +tagged, Number(tagged), tagged - 0,
                +dict, Number(dict), dict - 0,
                +sub, Number(sub), sub - 0, sub < 50, sub.valueOf(),
                new Date(sub).getTime(),
                +alt, Number(alt), alt - 0, alt.valueOf(), new Date(alt).getTime()
            ];
            return out.join("|");
        })()
    "#;
    let expected = "3001|7|7|7|true|7|9|9|9|s1|1000|1000|1000|11|11|11|42|42|42|true|\
                    42|1000|55|55|55|55|1000";
    assert_eq!(eval(source), expected);

    let cases = [
        (
            r#"const d = new Date(1000); +d; Number(d); d - 0; d < 2000;
               Date.prototype.valueOf = () => 77;
               [+d, Number(d), d - 0, d < 100, d.valueOf()].join("|")"#,
            "77|77|77|true|77",
        ),
        (
            r#"const d = new Date(1000); +d; Number(d); d - 0; d + 1;
               Object.defineProperty(Date.prototype, Symbol.toPrimitive, {
                   value: (h) => h === "number" ? 88 : "x", configurable: true
               });
               [+d, Number(d), d - 0, d + 1].join("|")"#,
            "88|88|88|x1",
        ),
        (
            r#"const d = new Date(1000); +d; Number(d); d - 0;
               delete Date.prototype.valueOf;
               [+d, Number(d), d - 0].join("|")"#,
            "NaN|NaN|NaN",
        ),
        (
            r#"const d = new Date(1000); +d; Number(d); d - 0; d + 1;
               delete Date.prototype[Symbol.toPrimitive];
               [+d, Number(d), d + 1].join("|")"#,
            "1000|1000|1001",
        ),
        (
            r#"const d = new Date(1000); +d; Number(d); d - 0;
               Object.defineProperty(Date.prototype, "valueOf", {
                   get() { return () => 66; }, configurable: true
               });
               [+d, Number(d), d - 0, d.valueOf()].join("|")"#,
            "66|66|66|66",
        ),
        (
            r#"const d = new Date(1000); JSON.stringify({ d });
               Date.prototype.valueOf = () => NaN;
               JSON.stringify({ d })"#,
            "{\"d\":null}",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn date_fast_paths_survive_gc_and_avoid_builtin_calls() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var d1 = new Date(1000);
                var d2 = new Date(250);
                function step() {
                    var copy = new Date(d1);
                    var zero = new Date(0);
                    var undef = new Date(undefined);
                    var now = new Date();
                    return +d1 + Number(d2) + (d1 - zero) + (d2 < d1 ? 1 : 0)
                        + copy.valueOf() + d2.getTime() + (+undef !== +undef ? 1 : 0)
                        + (now.getTime() === 0 ? 1 : 0);
                }
                step();
            "#,
        )
        .expect("setup");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(engine.eval_script("step()").expect("warm"), "3503");
    let before = crate::counters::total(crate::counters::Event::BuiltinCall);
    let result = engine
        .eval_script("let s = 0; for (let i = 0; i < 16; i++) s += step(); s")
        .expect("loop");
    let after = crate::counters::total(crate::counters::Event::BuiltinCall);
    assert_eq!(result, "56048");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(after - before, 0);
    }
}
