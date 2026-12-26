// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
fn capitalize_and_single_byte_case_shortcut() {
    let source = r#"
        (() => {
          const cap = (w) => w.charAt(0).toUpperCase() + w.slice(1);
          const nul = cap("\x00abc");
          const words = ["alpha", "beta", "a", "", "1abc", "0123456789ab", "\u00e9clair", "\ud83d\ude00a"];
          const c1 = words.map(cap).join("|");
          const c2 = [
            nul.length, nul.charCodeAt(0), nul.slice(1),
            "".toUpperCase(), "".toLowerCase(),
            "a".toUpperCase(), "Z".toLowerCase(),
            "@".toUpperCase(), "{".toUpperCase(),
            "a".toUpperCase(1, 2),
            String.prototype.toUpperCase.call("b"),
            String.prototype.toLowerCase.call("B"),
            String.prototype.toUpperCase.call(42),
            "\x00".toUpperCase().charCodeAt(0),
          ].join("|");
          return c1 + "||" + c2;
        })()
    "#;
    assert_eq!(
        eval(source),
        "Alpha|Beta|A||1abc|0123456789ab|Éclair|😀a||4|0|abc|||A|z|@|{|A|B|b|42|0"
    );
    if cfg!(feature = "gc_zeal") {
        return;
    }
    let mut engine = Engine::new().expect("engine");
    let before = total(Event::BuiltinCall);
    let out = engine
        .eval_script(
            "(function() { \
                 const cap = (w) => w.charAt(0).toUpperCase() + w.slice(1); \
                 const words = ['alpha', 'beta', 'gamma', 'delta']; \
                 let out = ''; \
                 for (let i = 0; i < 10; i++) { \
                     for (let j = 0; j < words.length; j++) out = cap(words[j]); \
                     out += '|' + 'Z'.toLowerCase(); \
                 } \
                 return out; \
             })()",
        )
        .expect("loop");
    assert_eq!(out, "Delta|z");
    assert_eq!(total(Event::BuiltinCall) - before, 0);
}
