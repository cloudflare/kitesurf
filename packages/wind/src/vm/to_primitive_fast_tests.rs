// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::error::ErrorKind;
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
