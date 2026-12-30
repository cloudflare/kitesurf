// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Only a variable that can be read before it is written starts as `undefined`. The functions
//! here get more arguments than they name, so any other one starts with an old value.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::{compile_source, instruction_words};
use crate::compiler::bytecode::{Opcode, PrimKind, decode_b, decode_bx, decode_c, decode_op};
use crate::value::ChunkId;

/// Returns how many registers `f` sets to `undefined` and how many instructions it takes. The
/// bodies call methods only, because a plain call passes an `undefined` of its own.
fn initialized(body: &str) -> (usize, usize) {
    let source = format!("[...[]]; function f(p, q) {{ {body}; return 0 }}");
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    let f = (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some("f"))
        .expect("f");
    let (mut registers, mut instructions, mut pc) = (0, 0, 0);
    while let Some(&word) = f.code.get(pc) {
        let count = match decode_op(word) {
            Opcode::LoadPrim if decode_bx(word) == PrimKind::Undefined as u16 => 1,
            Opcode::LoadPrims if decode_c(word) == PrimKind::Undefined as u8 => decode_b(word),
            _ => 0,
        };
        registers += usize::from(count);
        instructions += usize::from(count != 0);
        pc += instruction_words(word);
    }
    (registers, instructions)
}

#[test]
fn variables_written_first_get_no_initial_value() {
    for body in [
        "var a = 1, b = a; p.q(b)",
        "var a, b; a = p; b = a; p.q(a, b)",
        "var a; if (p) a = 1; else a = 2; p.q(a)",
        "var a; if (p) a = 1; else return 1; p.q(a)",
        "var a; if (p) { a = 1 } else { throw p } p.q(a)",
        "for (var i = 0, n = p.length; i < n; i++) { var x = p[i]; p.q(x) }",
        "for (var k in p) p.q(k)",
        "var m; while ((m = p.q()) !== null) p.q(m)",
        "var a; if (p && (a = p.b)) p.q(a)",
        "var a; if (!(p && (a = p.b))) return 1; p.q(a)",
        "var a; p && (a = p.b) && p.q(a)",
        "var a; (a = p.b) || (a = 1); p.q(a)",
        "var a = p ? 1 : 2; p.q(() => a)",
        "var a; do { a = p.q() } while (a)",
        "var a; for (;;) { a = p.q(); if (a) break } p.q(a)",
        "var a; switch (p) { case 1: a = 1; break; case 2: a = 2; break; default: a = 3 } p.q(a)",
        "var a; try { a = p.q() } catch (e) { a = 1 } p.q(a)",
        "var a; try { p.q() } finally { a = 1 } p.q(a)",
        "var a; try { a = p.q(); p.q(a) } catch (e) { return 1 } p.q(a)",
        "var { a, b: { c } } = p; p.q(a, c)",
        "var a = 1; p.q(function () { return a }, { m() { return a } })",
        "var unused, written; written = 1",
    ] {
        assert_eq!(initialized(body), (0, 0), "{body}");
    }
}

#[test]
fn a_row_of_variables_takes_one_instruction() {
    for (body, expected) in [
        ("var a, b, c; p.q(a, b, c)", (3, 1)),
        ("var a, b = 1, c; p.q(a, b, c)", (3, 1)),
        ("var a = 1, b, c = 1, d = 1; p.q(a, b, c, d)", (1, 1)),
        ("let a, b, c; p.q(a, b, c)", (3, 1)),
        ("let a; let b; { let c, d; p.q(a, b, c, d) }", (4, 1)),
        ("let a; if (p) { let b; p.q(a, b) }", (2, 2)),
        // The errors of an iterator are not made by calls, which would need a receiver.
        ("for (var k of p) p.q(k)", (0, 0)),
    ] {
        assert_eq!(initialized(body), expected, "{body}");
    }
}

#[track_caller]
fn check(rows: &[(&str, &str)]) {
    for (body, expected) in rows {
        let source = format!(
            "[...[]]; var log = [], q = (...all) => {{ log.push(all.map(String).join('+')) }};
             function f() {{ {body} }}
             var result = f(7, 7, 7, 7, 7, 7, 7, 7); log.push(result); log.join()"
        );
        let actual = crate::eval_fresh(&source).unwrap_or_else(|error| panic!("{body}: {error}"));
        assert_eq!(actual, *expected, "{body}");
    }
}

#[test]
fn an_early_read_sees_undefined() {
    let u = "undefined,";
    let expected = |values: &str| values.replace('u', "undefined") + ",";
    let rows = [
        ("var a; q(a)", u.to_owned()),
        ("q(a); var a = 1; q(a)", expected("u,1")),
        ("var a = a; q(a)", u.to_owned()),
        ("var a; a ??= 1; q(a)", expected("1")),
        ("var a; ({}).b ||= (a = 1); q(a)", expected("1")),
        ("var a; ({ b: 1 }).b ||= (a = 1); q(a)", u.to_owned()),
        ("if (0) var a = 1; q(a)", u.to_owned()),
        ("var a; for (; 0;) a = 1; q(a)", u.to_owned()),
        ("var a; for (a in {}); q(a)", u.to_owned()),
        (
            "for (var i = 0; i < 2; i++) { var x; q(x); x = i }",
            expected("u,0"),
        ),
        ("var a; 0 && (a = 1); q(a)", u.to_owned()),
        (
            "var a; if (0 || !(1 && (a = 0))) q(a); else q(a)",
            expected("0"),
        ),
        ("var a; if (1 || (a = 1)) q(a)", u.to_owned()),
        ("var a, o; o?.b(a = 1); q(a)", u.to_owned()),
        ("var a, o = null; o?.b[a = 1].c; q(a)", u.to_owned()),
        ("var a, b; [b = (a = 1)] = [2]; q(a, b)", expected("u+2")),
        (
            "var a; var { b = (a = 1) } = { b: 3 }; q(a, b)",
            expected("u+3"),
        ),
        (
            "var a; switch (3) { case 3: q(a); break; case (a = 1): }",
            u.to_owned(),
        ),
        (
            "var a; switch (3) { case 1: a = 1; case 3: q(a) }",
            u.to_owned(),
        ),
        ("var a; switch (3) { case 1: a = 1 } q(a)", u.to_owned()),
        (
            "var a; try { null.x; a = 1 } catch (e) { q(a) }",
            u.to_owned(),
        ),
        (
            "var a; try { null.x; a = 1 } catch (e) {} q(a)",
            u.to_owned(),
        ),
        ("var a; L: { if (1) break L; a = 1 } q(a)", u.to_owned()),
        ("var a; for (;;) { if (1) break; a = 1 } q(a)", u.to_owned()),
        (
            "var a; do { if (1) continue; a = 1 } while (q(a))",
            u.to_owned(),
        ),
        (
            "var a; L: for (var i = 0; i < 1; i++, q(a)) for (;;) { if (1) continue L; a = 1 }",
            u.to_owned(),
        ),
        ("g(); var a = 1; function g() { q(a) }", u.to_owned()),
        ("var g = () => a, a; q(g()); a = 1; q(g())", expected("u,1")),
        (
            "var a; class C { static [q(a)] = 1; static b = a }",
            u.to_owned(),
        ),
        ("var a; { let a = 1; } q(a)", u.to_owned()),
        ("var a; { let a; a = 1; } q(a)", u.to_owned()),
        (
            "var e; try { throw 1 } catch (e) { e = 2 } q(e)",
            u.to_owned(),
        ),
        ("var a; (() => { a = 1 }); q(a)", u.to_owned()),
        ("var a; ((b = (a = 1)) => b)(2); q(a)", u.to_owned()),
        ("var a; eval(''); q(a)", u.to_owned()),
        ("var a; with ({ a: 1 }) { a = 2 } q(a)", u.to_owned()),
        (
            "{ function g() {} } q(g()); { if (0) { function h() {} } } q(h)",
            expected("u,u"),
        ),
        ("return a; var a", String::new()),
    ];
    let rows: Vec<(&str, &str)> = rows
        .iter()
        .map(|(body, all)| (*body, all.as_str()))
        .collect();
    check(&rows);
}

#[test]
fn many_variables_and_deep_code_keep_their_initial_values() {
    let names: Vec<String> = (0..80).map(|n| format!("v{n}")).collect();
    let list = names.join(",");
    let deep = format!("var a; {}q(a){}", "if (1) {".repeat(60), "}".repeat(60));
    let sum = format!("var a; q(typeof ({}a))", "1 + ".repeat(5_000));
    check(&[
        (
            &format!("var {list}; q([{list}].every((v) => v === void 0))"),
            "true,",
        ),
        (
            &format!("var {list}; v0 = v79 = 1; q(v0, v1, v78, v79)"),
            "1+undefined+undefined+1,",
        ),
        (&deep, "undefined,"),
        (&sum, "number,"),
    ]);
}

/// Writes random functions with three variables. Nothing tells which of them the compiler sees
/// as written, but a copy that starts by writing `undefined` to each has to do the same.
struct Bodies {
    state: u32,
    loops: u32,
}

impl Bodies {
    fn pick(&mut self, count: u32) -> u32 {
        self.state = self
            .state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (self.state >> 16) % count
    }

    fn name(&mut self) -> &'static str {
        ["a", "b", "c"][self.pick(3) as usize]
    }

    fn list(&mut self, depth: u32) -> String {
        let count = self.pick(3) + 1;
        (0..count).map(|_| self.statement(depth)).collect()
    }

    fn value(&mut self, depth: u32) -> String {
        let (name, other) = (self.name(), self.name());
        if depth == 0 {
            return format!("({name} = n++)");
        }
        let depth = depth - 1;
        match self.pick(9) {
            0 => format!("({} && {})", self.value(depth), self.value(depth)),
            1 => format!("({} || {})", self.value(depth), self.value(depth)),
            2 => format!("(t() && {})", self.value(depth)),
            3 => format!("(t() ? {} : {})", self.value(depth), self.value(depth)),
            4 => format!("!{}", self.value(depth)),
            5 => format!("o?.[{}]", self.value(depth)),
            6 => format!("(t() ?? {})", self.value(depth)),
            7 => format!("q({name}, {})", self.value(depth)),
            _ => format!("({name} = {other})"),
        }
    }

    fn statement(&mut self, depth: u32) -> String {
        let (name, value) = (self.name(), self.value(2));
        if depth == 0 {
            return match self.pick(9) {
                0 | 1 => format!("{name} = n++;"),
                2 if self.loops > 0 => "if (t()) break;".to_owned(),
                3 if self.loops > 0 => "if (t()) continue;".to_owned(),
                4 => format!("later.push(() => {name});"),
                5 => format!("var {name} = {value};"),
                6 => "if (t()) return;".to_owned(),
                7 => format!("{value};"),
                _ => format!("q({name});"),
            };
        }
        let depth = depth - 1;
        match self.pick(9) {
            0 => format!("if ({value}) {{ {} }}", self.list(depth)),
            1 => format!(
                "if ({value}) {{ {} }} else {{ {} }}",
                self.list(depth),
                self.list(depth)
            ),
            2 => self.repeat(depth, |body| format!("while (t() && {value}) {{ {body} }}")),
            3 => self.repeat(depth, |body| {
                format!("do {{ {body} }} while (t() && {value});")
            }),
            4 => self.repeat(depth, |body| {
                format!("for ({name} = n; t(); {value}) {{ {body} }}")
            }),
            5 => {
                let clauses = [self.list(depth), self.list(depth), self.list(depth)];
                let [one, two, other] = clauses;
                format!("switch (n % 4) {{ case 0: {one} break; default: {other} case 2: {two} }}")
            }
            6 => {
                let (block, handler, last) = (self.list(depth), self.list(depth), self.list(depth));
                format!(
                    "try {{ {block} if (t()) throw 1; {name} = n; }} \
                     catch {{ {handler} }} finally {{ {last} }}"
                )
            }
            7 => format!(
                "L{depth}: {{ {} if (t()) break L{depth}; {value}; }}",
                self.list(depth)
            ),
            _ => format!("{{ {} }}", self.list(depth)),
        }
    }

    fn repeat(&mut self, depth: u32, write: impl FnOnce(String) -> String) -> String {
        self.loops += 1;
        let body = self.list(depth);
        self.loops -= 1;
        write(body)
    }
}

#[test]
fn random_functions_never_see_an_old_value() {
    let programs = if cfg!(feature = "gc_zeal") { 60 } else { 600 };
    let mut engine = crate::Engine::new().expect("engine");
    let mut failures = Vec::new();
    for seed in 0..programs {
        let mut bodies = Bodies {
            state: seed * 7919 + 1,
            loops: 0,
        };
        let body: String = (0..3).map(|_| bodies.statement(3)).collect();
        let source = format!(
            "[...[]]; var o, n, seed, fuel, log, later;
             function t() {{ seed = (seed * 75 + 74) % 65537; return --fuel > 0 && seed % 3 !== 0 }}
             function q(...all) {{ log.push(all.map(String).join('+')); return t() }}
             function plain() {{ var a, b, c; {body} q(a, b, c) }}
             function careful() {{ var a = void 0, b = void 0, c = void 0; {body} q(a, b, c) }}
             var results = [plain, careful].map((run) => {{
                 var all = [];
                 for (var i = 0; i < 6; i++) {{
                     seed = {seed} + i * 31; fuel = 30; n = i; log = []; later = [];
                     run('old', 'old', 'old', 'old', 'old', 'old', 'old', 'old');
                     all.push(log.concat(later.map((read) => read())).join()); }}
                 return all.join('|') }});
             results[0] === results[1] && !results[0].includes('old')"
        );
        let result = engine
            .eval_script(&source)
            .unwrap_or_else(|error| error.to_string());
        if result != "true" {
            failures.push(format!("{result}: {body}"));
        }
    }
    let count = failures.len();
    failures.truncate(4);
    assert!(failures.is_empty(), "{count} differ: {failures:#?}");
}

/// The analysis stops looking at code once every variable has its value or needs one. What it
/// skips must not count later, and a function further down can still have run before.
#[test]
fn code_that_is_skipped_does_not_change_the_result() {
    check(&[
        ("var a = 1; q(a); { let a = 2; q(a) } q(a)", "1,2,1,"),
        (
            "g(); var a = 1; q(a); function g() { q(a) }",
            "undefined,1,",
        ),
        (
            "if (1) { g(); var a = 1; function g() { q(a) } } q(a)",
            "undefined,1,",
        ),
        (
            "var a; { switch (2) { case 1: q(a = 1); let a; default: } } q(a)",
            "undefined,",
        ),
        (
            "var a; { switch (2) { case 1: let a; default: try { a = 1 } catch (e) { q(1) } } } q(a)",
            "1,undefined,",
        ),
        (
            "var a, b = 1; try { throw 0 } catch { q(b) } finally { q(a) } a = 2; q(a)",
            "1,undefined,2,",
        ),
        (
            "var a, b, n = 0; x: while (n++ < 2) {
                 while (1) { a = n; if (n < 2) continue x; b = a; break x }
             } q(a, b)",
            "2+2,",
        ),
    ]);
}

#[test]
fn closures_with_single_and_multiple_unresolved_vars_match_semantics() {
    for (body, expected) in [
        ("var a; p.q(() => a); a = 1; p.q(a)", (1, 1)),
        ("var a; p.q(() => p); a = 1; p.q(a)", (0, 0)),
        ("var a = 1, b; p.q(() => a + b); b = 2; p.q(a, b)", (1, 1)),
        ("var a; p.q((x = a) => x); a = 1; p.q(a)", (1, 1)),
        ("var a, b; p.q(() => b); a = 1; b = 2; p.q(a, b)", (1, 1)),
    ] {
        assert_eq!(initialized(body), expected, "{body}");
    }
}
