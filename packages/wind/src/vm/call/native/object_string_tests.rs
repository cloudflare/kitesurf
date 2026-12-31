// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::counters::{Event, total};
use crate::{Engine, eval_fresh};

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn get_prototype_of_shortcut_and_bailouts() {
    let source = r#"
        class A {} class B extends A {}
        const b = new B(), np = Object.create(null), o = {};
        const base = { k: 1 };
        Object.setPrototypeOf(o, base);
        let eNull = "", eUndef = "", eZero = "", eRef = "";
        try { Object.getPrototypeOf(null); } catch (e) { eNull = e.name; }
        try { Object.getPrototypeOf(undefined); } catch (e) { eUndef = e.name; }
        try { Object.getPrototypeOf(); } catch (e) { eZero = e.name; }
        try { Reflect.getPrototypeOf(1); } catch (e) { eRef = e.name; }
        let traps = 0;
        const px = new Proxy({}, { getPrototypeOf() { traps++; return base; } });
        const out = [
            Object.getPrototypeOf({}) === Object.prototype,
            Object.getPrototypeOf(b) === B.prototype,
            Object.getPrototypeOf(B.prototype) === A.prototype,
            Object.getPrototypeOf(np) === null,
            Object.getPrototypeOf(o) === base,
            Reflect.getPrototypeOf(b) === B.prototype,
            Reflect.getPrototypeOf(np) === null,
            Object.getPrototypeOf(1) === Number.prototype,
            Object.getPrototypeOf("s") === String.prototype,
            Object.getPrototypeOf(true) === Boolean.prototype,
            eNull, eUndef, eZero, eRef,
            Object.getPrototypeOf(px) === base, traps,
        ];
        out.join("|")
    "#;
    assert_eq!(
        eval(source),
        "true|true|true|true|true|true|true|true|true|true|\
         TypeError|TypeError|TypeError|TypeError|true|1"
    );
    assert_eq!(
        eval("Object.getPrototypeOf = () => 'replaced'; Object.getPrototypeOf({})"),
        "replaced"
    );
}

#[test]
fn object_value_of_shortcut_and_bailouts() {
    let source = r#"
        const obj = { a: 1 }, arr = [1];
        let traps = 0;
        const px = new Proxy({}, { get() { traps++; return Object.prototype.valueOf; } });
        let eNull = "", eUndef = "";
        try { Object.prototype.valueOf.call(null); } catch (e) { eNull = e.name; }
        try { Object.prototype.valueOf.call(undefined); } catch (e) { eUndef = e.name; }
        const bNum = Object.prototype.valueOf.call(42);
        const bStr = Object.prototype.valueOf.call("hi");
        const own = { valueOf() { return 7; } };
        const out = [
            obj.valueOf() === obj, arr.valueOf() === arr,
            Object.prototype.valueOf.call(px) === px, traps,
            eNull, eUndef,
            typeof bNum, +bNum, typeof bStr, "" + bStr,
            own.valueOf(),
        ];
        out.join("|")
    "#;
    assert_eq!(
        eval(source),
        "true|true|true|0|TypeError|TypeError|object|42|object|hi|7"
    );
    assert_eq!(
        eval("const o = {}; o.valueOf(); Object.prototype.valueOf = () => 99; o.valueOf()"),
        "99"
    );
}

#[test]
fn string_call_shortcut_mixed_values_and_bailouts() {
    let source = r#"
        let nullProtoErr = "";
        try { String(Object.create(null)); } catch (e) { nullProtoErr = e.name; }
        const out = [
            String(), String("abc"), String(0), String(42), String(-7),
            String(1.5), String(-0), String(NaN), String(Infinity),
            String(true), String(false), String(null), String(undefined),
            String({ a: 1 }), String([1, 2]), String([]), String(true, 123),
            String(Symbol("s")), String(10n), String({ toString() { return "custom"; } }),
            nullProtoErr, typeof new String("x"), (new String("x")).valueOf(),
        ];
        out.join("|")
    "#;
    assert_eq!(
        eval(source),
        "|abc|0|42|-7|1.5|0|NaN|Infinity|true|false|null|undefined|\
         [object Object]|1,2||true|Symbol(s)|10|custom|TypeError|object|x"
    );
}

#[test]
fn object_and_string_shortcuts_avoid_builtin_calls() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class A {} class B extends A {} \
             var b = new B(), np = Object.create(null), obj = { a: 1 }, arr = [1];",
        )
        .expect("setup");
    let before = total(Event::BuiltinCall);
    let out = engine
        .eval_script(
            "(function() { \
                 let n = 0; \
                 for (let i = 0; i < 10; i++) { \
                     if (Object.getPrototypeOf(b) === B.prototype) n++; \
                     if (Object.getPrototypeOf(np) === null) n++; \
                     if (Reflect.getPrototypeOf(b) === B.prototype) n++; \
                     if (obj.valueOf() === obj) n++; \
                     n += String().length + String(null).length + String(undefined).length \
                         + String(true).length + String(false).length + String(1.5).length \
                         + String(42).length + String('a').length + String(obj).length \
                         + String(arr).length; \
                 } \
                 return n; \
             })()",
        )
        .expect("loop");
    assert_eq!(out, "480");
    assert_eq!(total(Event::BuiltinCall) - before, 0);
}

#[test]
fn repeat_rope_pad_start_and_string_call_hot_shortcuts() {
    let source = r#"(() => {
        const counts = [0, 1, 2, 3, 5, 7, 8, 15, 16, 17, 32, 33, 64, 65, 100];
        for (const base of ["ab", "a", "\u00e9", "a\u2014"]) {
            for (const n of counts) {
                let want = "";
                for (let k = 0; k < n; k++) want += base;
                const got = base.repeat(n);
                if (got.length !== want.length || got !== want) {
                    return "rep:" + base + ":" + n;
                }
                if (want.length > 0) {
                    const mid = want.length >> 1;
                    if (got.charAt(mid) !== want.charAt(mid)) return "charAt:" + n;
                    if (got.slice(1, want.length - 1) !== want.slice(1, want.length - 1)) {
                        return "slice:" + n;
                    }
                    if (got.indexOf(base) !== 0) return "indexOf:" + n;
                }
                if (JSON.stringify(got) !== JSON.stringify(want)) return "json:" + n;
            }
        }
        if ("ab".repeat() !== "") return "rep-0arg";
        if ("ab".repeat(16, 99) !== "ab".repeat(16)) return "rep-extra";
        let negErr = "";
        try { "ab".repeat(-1); } catch (e) { negErr = e.name; }
        if (negErr !== "RangeError") return "rep-neg:" + negErr;

        for (let i = 0; i < 64; i++) {
            const s = String(i & 63);
            const got = s.padStart(4, "0");
            const want = (i < 10 ? "000" : "00") + s;
            if (got !== want) return "pad:" + i + ":" + got;
        }
        if ("".padStart(1, "x") !== "x") return "pad-1";
        if ("a".padStart(1, "x") !== "a") return "pad-same";
        if ("a".padStart(4) !== "   a") return "pad-space";
        if ("a".padStart(4, "") !== "a") return "pad-empty-fill";
        if ("a".padStart(20, "xy") !== "xyxyxyxyxyxyxyxyxyxa") return "pad-20";

        const strChecks = [
            [String(), ""],
            [String("ok"), "ok"],
            [String(0), "0"], [String(1), "1"], [String(2), "2"],
            [String(3), "3"], [String(4), "4"], [String(5), "5"],
            [String(6), "6"], [String(7), "7"], [String(8), "8"],
            [String(9), "9"],
            [String(42), "42"], [String(-7), "-7"], [String(1.5), "1.5"],
            [String(null), "null"], [String(undefined), "undefined"],
            [String(true), "true"], [String(false), "false"],
            [String(Symbol("s")), "Symbol(s)"], [String(12n), "12"],
            [String({ toString() { return "hi"; } }), "hi"],
        ];
        for (const [got, want] of strChecks) {
            if (got !== want) return "str:" + got + "!=" + want;
        }
        return "ok";
    })()"#;
    assert_eq!(eval(source), "ok");

    for snippet in [
        r#"let n = 0; for (let i = 0; i < 1000; i++) n += "ab".repeat(16).length; n"#,
        r#"let n = 0; for (let i = 0; i < 1000; i++) n += "a".padStart(20, "xy").length; n"#,
    ] {
        let mut fuel_engine = Engine::new().expect("fuel engine");
        fuel_engine.realm_mut().vm.reset_fuel(50);
        let err = fuel_engine.eval_script(snippet).expect_err("fuel");
        assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"function spinHot(n) {
                let t = 0;
                for (let i = 0; i < n; i++) {
                    t += "ab".repeat(16).length;
                    t += String(i & 63).padStart(4, "0").length;
                    t += String(5).length + String("ok").length;
                }
                return t;
            } spinHot(3);"#,
        )
        .expect("warm");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("spinHot(10)").expect("spin"), "390");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
}
