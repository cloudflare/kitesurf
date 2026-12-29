// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

use crate::counters::{Event, total};
use crate::{Engine, eval_fresh};

use super::run;

#[test]
fn numeric_predicates_string_search_trim_and_inline_array_match_v8() {
    let source = r##"(() => {
        const short = "x".repeat(35) + "lazy rest";
        const mid = "m".repeat(56) + "lazy";
        const long = "y".repeat(37) + "needle" + "y".repeat(257) + "lazy rest";
        const rep = "a".repeat(40) + "b";
        const pos17 = "x".repeat(17) + "lazy";
        const obj5 = { valueOf() { return 5; } };
        const thrower = { valueOf() { throw new Error("no"); } };
        const sym = Symbol();
        const big = 1n;

        const pred = [
            isFinite(0),
            isNaN(-0),
            Number.isFinite(),
            Number.isInteger(1.5),
            Number.isNaN(NaN),
            isFinite(Infinity),
            isNaN(undefined),
            Number.isFinite(-Infinity),
            Number.isInteger(null),
            Number.isNaN(42),
            isFinite("x"),
            Number.isFinite(1e20),
            isNaN(2147483648),
            Number.isInteger(true),
            Number.isNaN(false),
            isFinite("42"),
            isNaN(),
            Number.isFinite(""),
            Number.isInteger(obj5),
            Number.isNaN(sym),
            Number.isFinite(big),
            isFinite(-0),
            isNaN(NaN),
            Number.isInteger(0),
            Number.isInteger(thrower),
            isFinite(-Infinity),
            isNaN("x"),
            Number.isFinite(42),
            Number.isInteger(1e20),
            Number.isNaN(1.5),
            isFinite(2147483648),
            Number.isFinite(0),
            isNaN(Infinity),
            Number.isInteger(undefined),
            Number.isNaN(null),
            isNaN(true),
            Number.isFinite(false),
            Number.isInteger("42"),
            Number.isNaN(""),
            isFinite(),
            isNaN(obj5),
            isFinite(42),
            Number.isFinite(-0),
            Number.isInteger(sym),
            Number.isNaN(big),
            Number.isFinite(thrower),
            isFinite(NaN),
            isNaN(1.5),
            Number.isInteger(Infinity),
            Number.isNaN(1e20),
            isFinite(undefined),
            Number.isFinite(2147483648),
            isNaN(-Infinity),
            Number.isInteger(false),
            Number.isNaN(true),
            isNaN(null),
            Number.isFinite("42"),
        ].join(",");

        const tagErr = (f) => { try { f(); return "F"; } catch (e) { return e.name === "TypeError" ? "T" : e.name; } };
        const throws = [
            () => isNaN(Symbol()),
            () => isNaN(1n),
            () => isFinite(Symbol()),
            () => isFinite(1n),
        ].map(tagErr).join("");
        const reThrows = [
            () => short.includes(/x/),
            () => short.startsWith(/x/),
            () => short.endsWith(/x/),
        ].map(tagErr).join("");

        const strRes = [
            short.indexOf("lazy", -5),
            short.indexOf("missing"),
            short.indexOf("lazy", NaN),
            short.indexOf("z", 37),
            mid.indexOf("lazy", 56),
            long.indexOf("lazy", -1),
            long.lastIndexOf("needle", 999),
            short.includes("lazy"),
            short.includes("nope"),
            short.includes("lazy", 35),
            short.includes("lazy", -5),
            short.includes("", 999),
            "a\u{1F600}b".startsWith("a\u{1F600}"),
            "a\u{1F600}b".endsWith("\u{1F600}b"),
            short.startsWith("lazy", 35),
            short.startsWith("lazy", 36),
            short.startsWith("", 999),
            short.startsWith("lazy", -1),
            short.endsWith("rest"),
            short.endsWith("lazy", 39),
            short.endsWith("rest", 999),
            short.endsWith("lazy", -1),
            "a\u{1F600}b".includes("\u{1F600}"),
            rep.indexOf("", 41),
            pos17.lastIndexOf("lazy", 999),
            short.lastIndexOf("missing"),
            short.lastIndexOf("lazy", NaN),
            short.lastIndexOf("lazy", 38),
            short.lastIndexOf("lazy", 34),
            rep.lastIndexOf("a", 5),
            mid.lastIndexOf("lazy"),
            rep.lastIndexOf("", NaN),
            "\t\n\v\f\r \u00A0some value \u00A0\r\n\t".trim(),
            "  hi  ".trim(),
            " \t\n\v\f\r \u00A0".trim(),
            "plain".trim(),
            "\uFEFFhi\u2028".trim(),
            "\uFEFF1\u2028".trim(),
            " 1 ".trim(),
            (() => { const saved = String.prototype.includes; String.prototype.includes = () => false; const r = short.includes("lazy") === false; String.prototype.includes = saved; return r; })(),
            short.includes("lazy") === true,
            (() => { const saved = String.prototype.trim; String.prototype.trim = () => "mutated"; const r = " x ".trim() === "mutated"; String.prototype.trim = saved; return r; })(),
        ].join(",");

        Object.prototype[0] = "hit";
        const hpIdx = [,].indexOf("hit");
        const hpInc = [,].includes("hit");
        const hpLast = [,].lastIndexOf("hit");
        delete Object.prototype[0];
        const arrRes = [
            [10].indexOf(10),
            [10].lastIndexOf(20),
            [10, 20].indexOf(20, 1),
            [10, 20, 30].indexOf(30),
            [10, 20, 30].lastIndexOf(30, 1),
            [10, 20].includes(20),
            [10].includes(20),
            ["a"].includes("a"),
            [10, 20, 30].includes(10, 1),
            ["a"].indexOf("a"),
            [-0].lastIndexOf(0),
            [10, 20].lastIndexOf(20),
            ["a"].lastIndexOf("b"),
            [undefined].indexOf(undefined),
            [NaN].indexOf(NaN),
            [NaN].includes(NaN),
            [undefined].lastIndexOf(undefined),
            [NaN].lastIndexOf(NaN),
            [-0].indexOf(1),
            [-0].includes(0),
            hpIdx,
            [undefined].includes(undefined),
            hpLast,
            [,].includes(undefined),
            [,].indexOf(undefined),
            hpInc,
            [,].lastIndexOf(undefined),
        ].join(",");
        return [pred, throws + "|" + reThrows, strRes, arrRes].join("\n");
    })()"##;
    assert_eq!(
        eval_fresh(source).expect("numeric predicates and string/array shortcuts"),
        concat!(
            "true,false,false,false,true,false,true,false,false,false,false,true,false,false,",
            "false,true,true,false,false,false,false,true,true,true,false,false,true,true,true,",
            "false,true,true,false,false,false,false,false,false,false,false,false,true,true,",
            "false,false,false,false,false,false,false,false,true,false,false,false,false,false\n",
            "TTTT|TTT\n",
            "35,-1,35,37,56,300,37,true,false,true,true,true,true,true,true,false,true,false,",
            "true,true,true,false,true,41,17,-1,35,35,-1,5,56,41,some value,hi,,plain,hi,1,1,",
            "true,true,true\n",
            "0,-1,1,2,-1,true,false,true,false,0,0,1,-1,0,-1,true,0,-1,-1,true,0,true,0,true,",
            "-1,true,-1",
        )
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            r#"var text = "hello lazy rests", path = "/prod/item42", padded = "  hi  ";
               var a1 = [10], a3 = [10, 20, 30], s1 = ["a"];
               function spin(n) {
                   var s = 0;
                   for (var i = 0; i < n; i++) {
                       s += isNaN(i) ? 0 : 1;
                       s += isFinite(1.5) ? 1 : 0;
                       s += Number.isInteger(i) ? 1 : 0;
                       s += Number.isFinite(i) ? 1 : 0;
                       s += Number.isNaN(i) ? 0 : 1;
                       s += text.indexOf("lazy");
                       s += text.includes("rests") ? 1 : 0;
                       s += path.startsWith("/prod") ? 1 : 0;
                       s += path.endsWith("42") ? 1 : 0;
                       s += text.lastIndexOf("o");
                       s += padded.trim().length;
                       s += a1.indexOf(10);
                       s += a3.includes(20) ? 1 : 0;
                       s += a3.lastIndexOf(20);
                       s += s1.indexOf("a");
                       s += s1.includes("a") ? 1 : 0;
                       s += s1.lastIndexOf("a");
                   }
                   return s;
               }"#,
        );
        run(&mut engine, "spin(4)");
        let before = total(Event::BuiltinCall);
        run(&mut engine, "spin(8)");
        assert_eq!(total(Event::BuiltinCall), before);
    }
}

#[test]
fn search_shortcuts_spend_and_exhaust_fuel() {
    let mut engine = Engine::new().expect("engine");
    let fwd_text = format!("{}z", "a".repeat(95));
    let rev_text = format!("z{}", "a".repeat(95));
    let short_text = format!("{}z", "a".repeat(15));
    run(
        &mut engine,
        &format!(
            r#"var arr = []; for (var i = 0; i < 96; i++) arr.push(i);
               var fwd = "{fwd_text}";
               var rev = "{rev_text}";
               var shortText = "{short_text}";
               function arrIdx(x) {{ return arr.indexOf(x); }}
               function arrInc(x) {{ return arr.includes(x); }}
               function arrLast(x) {{ return arr.lastIndexOf(x); }}
               function strIdx(s, p) {{ return s.indexOf(p); }}
               function strInc(s, p) {{ return s.includes(p); }}
               function strLast(s, p) {{ return s.lastIndexOf(p); }}
               for (var w = 0; w < 2; w++) {{
                   arrIdx(31); arrInc(31); arrLast(64);
                   strIdx(fwd, "z"); strInc(fwd, "z"); strLast(rev, "z");
               }}"#
        ),
    );
    let cases = [
        ("arrIdx(95)", "95"),
        ("arrInc(95)", "true"),
        ("arrLast(0)", "0"),
        (r#"strIdx(fwd, "z")"#, "95"),
        (r#"strInc(fwd, "z")"#, "true"),
        (r#"strLast(rev, "z")"#, "0"),
    ];
    for (expr, expected) in cases {
        engine.realm_mut().vm.reset_fuel(4);
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script(expr).expect(expr), expected, "{expr}");
        assert_eq!(engine.realm().vm.fuel, 1, "{expr}");
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(total(Event::BuiltinCall) - before, 0, "{expr}");
        }
        engine.realm_mut().vm.reset_fuel(3);
        let err = engine.eval_script(expr).expect_err(expr);
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError, "{expr}");
        assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE, "{expr}");
        assert_eq!(engine.realm().vm.fuel, 0, "{expr}");
    }
    for expr in ["arrIdx(0)", r#"strIdx(rev, "z")"#] {
        engine.realm_mut().vm.reset_fuel(0);
        let err = engine.eval_script(expr).expect_err(expr);
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError, "{expr}");
        assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE, "{expr}");
        assert_eq!(engine.realm().vm.fuel, 0, "{expr}");
    }
    for expr in ["arrIdx(15)", r#"strIdx(shortText, "z")"#] {
        engine.realm_mut().vm.reset_fuel(10);
        assert_eq!(engine.eval_script(expr).expect(expr), "15", "{expr}");
        assert_eq!(engine.realm().vm.fuel, 10, "{expr}");
        assert_eq!(engine.eval_script(expr).expect(expr), "15", "{expr}");
        assert_eq!(engine.realm().vm.fuel, 9, "{expr}");
    }
}
