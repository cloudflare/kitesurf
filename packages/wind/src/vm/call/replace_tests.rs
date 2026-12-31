// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for in-loop global RegExp replacer callbacks and their fallbacks.
//! Covers fast and slow return values, reentrancy, GC, and fuel parity.

use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};

use crate::vm::FUEL_EXHAUSTED_MESSAGE;
use crate::Engine;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| error.to_string())
}

#[test]
fn in_loop_replace_fast_and_argument_handling() {
    let dictionary = r#"
        (() => {
            const d = {
                a: "alpha", ab: "pair", b: "beta",
                abcdefg: "seven", abcdefgh: "eight",
            };
            return "a ab b abcdefg abcdefgh a ab".replace(/\b\w+\b/g, function(m) {
                return d[m];
            });
        })()
    "#;
    assert_eq!(eval(dictionary), "alpha pair beta seven eight alpha pair");

    let aliased = r#"
        (() => {
            return "a b c".replace(/\w/g, function(m, off, s, extra) {
                m = "mut";
                off = -1;
                s = "x";
                if (extra !== undefined || arguments[2] !== "x") return "BAD";
                return "[" + arguments[0] + "@" + arguments[1] + "]";
            });
        })()
    "#;
    assert_eq!(eval(aliased), "[mut@-1] [mut@-1] [mut@-1]");

    let captured = r#"
        (() => {
            return "a bb ccc".replace(/\w+/g, function(m, off, s, extra) {
                const seen = m + ":" + off;
                m = "mut";
                off = -1;
                s = "x";
                if (extra !== undefined) return "BAD";
                return seen;
            });
        })()
    "#;
    assert_eq!(eval(captured), "a:0 bb:2 ccc:5");
}

#[test]
fn non_ascii_utf16_and_zero_length_matches() {
    let latin1 = r#"
        (() => {
            return "\u00e9 \u00ff \u00e9".replace(/[\u00e9\u00ff]/g, function(m) {
                return m === "\u00e9" ? "E" : "Y";
            });
        })()
    "#;
    assert_eq!(eval(latin1), "E Y E");

    let latin_ascii = r#"
        (() => {
            return "\u00e9 ab \u00e9 ab".replace(/ab/g, (m) => m.toUpperCase());
        })()
    "#;
    assert_eq!(eval(latin_ascii), "\u{00e9} AB \u{00e9} AB");

    let astral = r#"
        (() => {
            return "a\u{1F600}b\u{1F600}".replace(/\u{1F600}/gu, (m, off) => "<" + off + ">");
        })()
    "#;
    assert_eq!(eval(astral), "a<1>b<4>");

    let wide_return = r#"
        (() => {
            return "a b".replace(/\w/g, () => "\u03b1");
        })()
    "#;
    assert_eq!(eval(wide_return), "\u{03b1} \u{03b1}");

    let empty_ascii = r#"
        (() => {
            return "ab".replace(/(?:)/g, (m, i) => "[" + i + "]");
        })()
    "#;
    assert_eq!(eval(empty_ascii), "[0]a[1]b[2]");

    let empty_astral = r#"
        (() => {
            return "a\u{1F600}b".replace(/(?:)/gu, (m, i) => "[" + i + "]");
        })()
    "#;
    assert_eq!(eval(empty_astral), "[0]a[1]\u{1F600}[3]b[4]");
}

#[test]
fn return_value_types_and_error_stacks() {
    let types = r#"
        (() => {
            const values = [
                undefined, null, true, false, 42, -7, 1.5, 99n,
                { toString() { return "OBJ"; } },
            ];
            let i = 0;
            return "a b c d e f g h i".replace(/\w/g, () => values[i++]);
        })()
    "#;
    assert_eq!(eval(types), "undefined null true false 42 -7 1.5 99 OBJ");

    let errors = r#"
        (() => {
            let symbolTypeError = false;
            try {
                "a".replace(/a/g, () => Symbol("x"));
            } catch (e) {
                symbolTypeError = e instanceof TypeError;
            }
            let classTypeError = false;
            class C {}
            try {
                "a".replace(/a/g, C);
            } catch (e) {
                classTypeError = e instanceof TypeError;
            }
            const stacks = [];
            "a b".replace(/\w/g, function myReplacerCb() {
                return {
                    toString() {
                        stacks.push(
                            String((new Error().stack || "").includes("myReplacerCb")),
                        );
                        return "x";
                    },
                };
            });
            if (!symbolTypeError || !classTypeError) return "bad";
            return stacks.join();
        })()
    "#;
    assert_eq!(eval(errors), "false,false");
}

#[test]
fn reentrant_replace_sort_nesting_and_exceptions() {
    let nested = r#"
        (() => {
            return "a1 b2".replace(/\w+/g, (outer) =>
                outer.replace(/\d/g, (d) => "(" + outer + ":" + d + ")"),
            );
        })()
    "#;
    assert_eq!(eval(nested), "a(a1:1) b(b2:2)");

    let sort_and_replace = r#"
        (() => {
            const arr = ["b2", "c3", "a1"];
            arr.sort((a, b) => {
                const x = a.replace(/\d/g, () => "");
                const y = b.replace(/\d/g, () => "");
                return x < y ? -1 : x > y ? 1 : 0;
            });
            const first = arr.join(",");
            const second = "1c 2a 3b".replace(/\w+/g, function(m) {
                const a = [m, m];
                a.sort((x, y) => (x < y ? -1 : x > y ? 1 : 0));
                return a[0];
            });
            return first + "|" + second;
        })()
    "#;
    assert_eq!(eval(sort_and_replace), "a1,b2,c3|1c 2a 3b");

    let throws = r#"
        (() => {
            const log = [];
            try {
                "a b".replace(/\w/g, function outer() {
                    try {
                        "1 2".replace(/\d/g, function inner() {
                            throw new Error("inner");
                        });
                    } catch (e) {
                        log.push("inner");
                    }
                    throw new Error("outer");
                });
            } catch (e) {
                log.push("outer");
            }
            const after = "a b".replace(/\w/g, (m) => m.toUpperCase());
            return "ok:" + log.join(":") + "|" + after;
        })()
    "#;
    assert_eq!(eval(throws), "ok:inner:outer|A B");
}

#[test]
fn callback_kinds_and_template_ranges() {
    let kinds = r#"
        (() => {
            const sloppy = "a b".replace(/\w/g, function() {
                return this === globalThis ? "G" : "x";
            });
            const strict = "a b".replace(/\w/g, function() {
                "use strict";
                return this === undefined ? "U" : "x";
            });
            let up = true;
            const captured = "a b".replace(/\w/g, (m) => (up ? m.toUpperCase() : "x"));
            const bound = "a b".replace(
                /\w/g,
                function(prefix, m) { return prefix + m; }.bind(null, "P:"),
            );
            const proxy = "a b".replace(
                /\w/g,
                new Proxy(function(m) { return "[" + m + "]"; }, {}),
            );
            const native = "a b".replace(/\w/g, String);
            return [sloppy, strict, captured, bound, proxy, native].join("|");
        })()
    "#;
    assert_eq!(eval(kinds), "G G|U U|A B|P:a P:b|[a] [b]|a b");

    let template = r#"
        (() => {
            const r = /ab/g;
            r.lastIndex = 99;
            const out = "xabyabz".replace(r, "[$&|$`|$'|$$]");
            return out + "|" + r.lastIndex + "|" + RegExp.lastMatch;
        })()
    "#;
    assert_eq!(eval(template), "x[ab|x|yabz|$]y[ab|xaby|z|$]z|0|ab");
}

#[test]
fn crosses_tier_up_boundary_with_gc_allocations() {
    let source = r#"
        (() => {
            const input = "ab ".repeat(5000);
            const d = { ab: "XY" };
            const junk = [];
            let ok = true;
            const out = input.replace(/\w+/g, function(m, off) {
                if ((off & 255) === 0) {
                    const o = { m, off };
                    junk.push(o);
                    if (o.m !== m || o.off !== off) ok = false;
                }
                return d[m];
            });
            return [out.length, out.slice(0, 6), out.slice(-3), ok && junk.length > 0].join(",");
        })()
    "#;
    assert_eq!(eval(source), "15000,XY XY ,XY ,true");
}

#[test]
fn ascii_stage_flushes_across_boundaries_and_large_pieces() {
    let source = r#"
        (() => {
            const parts = [];
            for (let i = 0; i < 200; i++) {
                parts.push("a" + String.fromCharCode(97 + (i % 26)));
            }
            const input = parts.join(" ");
            const out = input.replace(/\w+/g, (m, off) => {
                if (off === 0) return "";
                if (m === "ab") return "Z";
                if (m === "ac") return "0123456789abcdef";
                return m.toUpperCase();
            });
            const big = "x" + ".".repeat(600) + "y";
            const bigOut = big.replace(/[xy]/g, (m) => m.repeat(600));
            return [
                out.length,
                out.slice(0, 26),
                out.slice(-11),
                bigOut.length,
                bigOut[0],
                bigOut[600],
                bigOut[1200],
                bigOut[1799],
            ].join("|");
        })()
    "#;
    assert_eq!(
        eval(source),
        "701| Z 0123456789abcdef AD AE |AO AP AQ AR|1800|x|.|y|y"
    );
}

#[test]
fn staged_ascii_interleaves_with_utf16_latin1_slices_and_objects() {
    let source = r#"
        (() => {
            const values = [
                "A",
                "\u03b1\u03b2",
                "plain",
                "\u00e9",
                "abcdefghijklmnopqr".slice(1, 17),
                42,
                { toString() { return "OBJ"; } },
            ];
            const map = {
                aa: values[0],
                bb: values[1],
                cc: values[2],
                dd: values[3],
                ee: values[4],
                ff: values[5],
                gg: values[6],
            };
            const input = "aa bb cc dd ee ff gg ".repeat(30);
            const out = input.replace(/\w\w/g, (m) => map[m]);
            return [out.length, out.slice(0, 37), out.slice(-37)].join("|");
        })()
    "#;
    assert_eq!(
        eval(source),
        concat!(
            "1110|A \u{03b1}\u{03b2} plain \u{00e9} bcdefghijklmnopq 42 OBJ ",
            "|A \u{03b1}\u{03b2} plain \u{00e9} bcdefghijklmnopq 42 OBJ "
        )
    );
}

#[test]
fn reuses_idle_replace_state_across_calls_throws_and_nesting() {
    let source = r#"
        (() => {
            const normal = "ab cd ab".replace(/\w\w/g, (m) => m.toUpperCase());
            let thrown = "";
            try {
                "ab cd".replace(/\w\w/g, (m) => {
                    if (m === "cd") throw new Error("boom");
                    return m + "!";
                });
            } catch (e) {
                thrown = e.message;
            }
            const nested = "aa bb".replace(/\w+/g, (outer) => {
                const prefix = outer[0];
                return outer + ":" + "x y".replace(/[xy]/g, (c) => prefix + c);
            });
            const after = "ab cd".replace(/\w\w/g, (m) => m + m);
            return [normal, thrown, nested, after].join("|");
        })()
    "#;
    assert_eq!(eval(source), "AB CD AB|boom|aa:ax ay bb:bx by|abab cdcd");
}

fn run_replace(
    engine: &mut Engine,
    source: &str,
    fuel: u64,
) -> (Result<String, String>, u64, String) {
    engine.eval_script("calls = 0;").expect("reset calls");
    engine.realm_mut().vm.reset_fuel(fuel);
    let outcome = engine
        .eval_script(source)
        .map_err(|error| error.message.clone());
    let remaining = engine.realm().vm.fuel;
    engine.realm_mut().vm.reset_fuel(u64::MAX);
    let calls = engine.eval_script("calls").expect("calls");
    (outcome, remaining, calls)
}

#[test]
fn in_loop_replace_matches_bound_fuel_budget() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var calls = 0; var s = 'a b c d e f g h i j'; \
             function f(m) { calls++; return m.toUpperCase(); } \
             var bf = f.bind(null);",
        )
        .expect("setup");
    let mut exhausted = false;
    for fuel in 1..=20 {
        let plain = run_replace(&mut engine, "s.replace(/\\w/g, f)", fuel);
        let bound = run_replace(&mut engine, "s.replace(/\\w/g, bf)", fuel);
        assert_eq!(plain, bound, "fuel {fuel}");
        if plain.0 == Err(FUEL_EXHAUSTED_MESSAGE.to_owned()) {
            assert_eq!(plain.1, 0, "fuel {fuel}");
            exhausted = true;
        }
    }
    assert!(exhausted, "no fuel value exhausted the budget");
}

#[test]
fn cached_ascii_replace_short_words_reentrancy_and_large_output() {
    let source = r#"
        (() => {
            const out = [];
            out.push("aaaa".replace(/a/g, () => "b"));
            out.push("aaaa".replace(/a/g, () => ""));
            out.push("the foo bar baz the foo bar".replace(/\b\w+\b/g,
                w => ({the: "T", foo: "F", bar: "B", baz: "Z"})[w]));
            out.push("a b c d e".replace(/\w/g,
                (m, i) => i === 4 ? "\u00e9" : m.toUpperCase()));
            out.push("a1 b2 c3 d4".replace(/\w+/g,
                m => m.replace(/\d/g, d => String(Number(d) + 1))));
            const big = "x ".repeat(10000).replace(/\w+/g,
                () => "0123456789".repeat(6));
            out.push([big.length, big.slice(0, 12), big.slice(-12)].join(":"));
            return out.join("|");
        })()
    "#;
    assert_eq!(
        eval(source),
        concat!(
            "bbbb||T F B Z T F B|A B \u{00e9} D E|a2 b3 c4 d5|",
            "610000:012345678901:90123456789 "
        )
    );
}
