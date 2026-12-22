// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Script roots: completion values, hoisted declarations and `switch`, checked against the
//! AST compiler, and proof that ordinary scripts are compiled once.

use super::*;
use crate::compiler::verify::instruction_words;
use crate::vm::Vm;

#[track_caller]
pub(super) fn assert_single(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for &(source, expected) in cases {
        let single = run_single(source);
        let ast = run_ast(source);
        let expected = Ok(expected.to_string());
        if single.as_ref() != Some(&expected) || ast != expected {
            failures.push(format!("{source}: single {single:?}, ast {ast:?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn scripts_not_ending_in_an_expression_compile_once() {
    assert_single(&[
        ("var n = 1; if (n) { n = 2; }", "i2"),
        ("var n = 0; for (var i = 0; i < 3; i++) { n += i; }", "i3"),
        ("var n = 0; while (n < 3) { n++; }", "i2"),
        ("var n = 0; do { n += 2; } while (n < 5);", "i6"),
        (
            "var n = 1; switch (n) { case 1: n = 7; break; default: n = 8; }",
            "i7",
        ),
        ("var a = 1, b = 2;", "undefined"),
        ("let a; const b = 2;", "undefined"),
        ("function f() { return 1; }", "undefined"),
        ("function f() { return 4; } f(); var after = 1;", "i4"),
        ("function f() { return 4; } f(); let after = 1;", "i4"),
        ("function f() { return 4; } f(); function after() {}", "i4"),
        ("(function () { return 5; })(); ;", "i5"),
        ("var o = {}; o.x = 3; { var y = 1; }", "i3"),
    ]);
}

#[test]
fn large_scripts_with_a_switch_compile_once() {
    let mut source = String::new();
    for index in 0..120 {
        source.push_str(&format!(
            "function pick{index}(k) {{ switch (k) {{ case 0: return {index}; \
             default: return -1; }} }}\n"
        ));
    }
    source.push_str("var total = 0; for (var i = 0; i < 2; i++) { total += pick7(i); }");
    assert!(source.len() > 4096);
    assert_single(&[(&source, "i6")]);
}

#[test]
fn completion_values_follow_the_last_statement_with_a_value() {
    assert_single(&[
        ("1; if (true) {}", "undefined"),
        ("1; if (false) { 2; }", "undefined"),
        ("1; if (true) { 2; } else { 3; }", "i2"),
        ("1; if (false) 2; else 3;", "i3"),
        ("1; {}", "i1"),
        ("1; { 2; }", "i2"),
        ("1; { var x = 2; }", "i1"),
        ("{}", "undefined"),
        (";", "undefined"),
        ("1; ;", "i1"),
        ("1; while (false) { 2; }", "undefined"),
        ("1; do { 2; break; } while (true);", "i2"),
        ("1; do { 2; if (true) break; } while (true);", "undefined"),
        ("1; do { 2; { 3; break; } } while (true);", "i3"),
        ("1; do { 2; break; 3; } while (true);", "i2"),
        ("1; do { 2; continue; 3; } while (false);", "i2"),
        ("1; do { 2; { break; } } while (true);", "i2"),
        ("1; do { 2; continue; } while (false);", "i2"),
        ("1; do { while (true) { 2; break; } } while (false);", "i2"),
        (
            "1; do { while (true) { 2; break; } 3; } while (false);",
            "i3",
        ),
        ("var i = 4; do { i++; } while (false);", "i4"),
        ("{ let i = 4; i++; }", "i4"),
        ("{ let i = '4'; i++; }", "i4"),
        ("for (let i = 0; i < 3; i++) { i; }", "i2"),
        ("for (let i = 0; i < 3; i++) { let j = i; j++; }", "i2"),
        (
            "for (let i = 0; i < 3; i++) { if (i === 1) i * 10; }",
            "undefined",
        ),
        ("for (var i = 0; i < 3; i++) i ? 'a' : 'b';", "sa"),
        ("1; switch (null) {}", "undefined"),
        ("2; switch ('a') { default: case 'a': 3; }", "i3"),
        (
            "6; switch ('a') { case 'a': 7; case 'b': break; default: }",
            "i7",
        ),
        ("7; switch ('b') { case 'a': 8; default: }", "undefined"),
        (
            "9; switch ('b') { default: case 'a': 10; case 'b': 11; }",
            "i11",
        ),
        (
            "4; do { switch ('a') { case 'a': continue; } } while (false)",
            "undefined",
        ),
        (
            "5; do { switch ('a') { case 'a': { 6; continue; } } } while (false)",
            "i6",
        ),
        ("3; function f() { 9; }", "i3"),
    ]);
}

#[test]
fn switch_tests_run_in_order_and_fall_through() {
    let setup = "var log = ''; function c(v) { log += v; return v; } \
        function pick(k) { switch (k) { case c(1): log += 'a'; case c(2): log += 'b'; break; \
        default: log += 'd'; case c(3): log += 'e'; return log; case c(4): log += 'f'; } \
        return log + '.'; } ";
    for (call, expected) in [
        ("pick(1)", "s1ab."),
        ("pick(2)", "s12b."),
        ("pick(3)", "s123e"),
        ("pick(4)", "s1234f."),
        ("pick(5)", "s1234de"),
        ("pick('1')", "s1234de"),
    ] {
        assert_single(&[(&format!("{setup}{call}"), expected)]);
    }
    assert_single(&[
        (
            "function f(k) { switch (k) { default: return 1; } } f(0)",
            "i1",
        ),
        (
            "function f(k) { switch (k) { default: k = 5; } return k; } f(0)",
            "i5",
        ),
        (
            "function f(k) { switch (k) { case 1: } return k; } f(1)",
            "i1",
        ),
        (
            "function f(k) { var s = 0; for (var i = 0; i < 4; i++) { switch (i) { \
             case k: continue; case 3: break; default: s += 10; } s += i; } return s; } f(1)",
            "i25",
        ),
        (
            "function f(k) { switch (k) { case 1: var a = 'x'; return a; case 2: var a = 'y'; \
             return a; } } f(1) + f(2)",
            "sxy",
        ),
        (
            "function f(k) { switch (k) { case 1: { let a = k; return () => a; } } } f(1)()",
            "i1",
        ),
    ]);
}

#[test]
fn declarations_run_before_the_code_above_them() {
    assert_single(&[
        (
            "var seen = [globalThis.hasOwnProperty('late'), typeof globalThis.helper].join(); \
             var late = 1; function helper() {} seen",
            "strue,function",
        ),
        (
            "globalThis.seen = typeof globalThis.helper; function helper() {} let kept = 1;",
            "sfunction",
        ),
        (
            "if (false) { var g = 1; } g + ':' + globalThis.hasOwnProperty('g')",
            "sundefined:true",
        ),
        ("let x; x", "undefined"),
        ("let x; typeof x; let y;", "sundefined"),
    ]);
    let early = "var run = globalThis['ev' + 'al']; run('late'); let late = 1;";
    let expected = Err("ReferenceError:Cannot access 'late' before initialization".to_string());
    assert_eq!(run_single(early), Some(expected.clone()));
    assert_eq!(run_ast(early), expected);
}

fn compile_in(vm: &mut Vm, source: &str, single: bool) -> ChunkId {
    if single {
        return try_compile_script_single_pass(source, &mut vm.heap, &mut vm.atoms, &mut vm.chunks)
            .unwrap_or_else(|| panic!("single-pass bailed on {source}"))
            .expect("compile");
    }
    let program = parse_script(source, &mut vm.atoms, false).expect(source);
    compile_script(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks, false).expect(source)
}

fn run_in(vm: &mut Vm, source: &str, single: bool) -> String {
    let id = compile_in(vm, source, single);
    execute(vm, id)
}

pub(super) fn execute(vm: &mut Vm, id: ChunkId) -> String {
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    match vm.execute_chunk(id, this, &[], &mut DefaultHost) {
        Ok(value) => show(vm, value),
        Err(error) => format!("{:?}:{}", error.kind, error.message),
    }
}

#[test]
fn a_rejected_declaration_stops_the_script_before_any_code() {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let setup = "var log = ''; Object.defineProperty(globalThis, 'locked', { value: 1 });";
    run_in(vm, setup, false);
    for single in [true, false] {
        let error = run_in(vm, "log += 'ran'; let locked = 2;", single);
        assert!(error.starts_with("SyntaxError:"), "{single}: {error}");
        assert_eq!(run_in(vm, "log", false), "s", "{single}");
    }
}

/// Writes random programs whose loops stop when `t()` runs out of fuel, so both compilers
/// can run them and compare the completion value and the order of calls.
struct Programs {
    state: u32,
    next: u32,
    declares: bool,
}

impl Programs {
    fn pick(&mut self, count: u32) -> u32 {
        self.state = self
            .state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (self.state >> 16) % count
    }

    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }

    fn simple(&mut self) -> String {
        let id = self.id();
        match self.pick(6) {
            0 => format!("{id};"),
            1 => format!("v = {id};"),
            2 => "v++;".to_string(),
            3 => format!("v ? f({id}) : v;"),
            _ => format!("f({id});"),
        }
    }

    fn list(&mut self, depth: u32, loops: u32, breaks: u32) -> String {
        let count = self.pick(4);
        (0..count)
            .map(|_| self.statement(depth, loops, breaks))
            .collect()
    }

    fn body(&mut self, depth: u32, loops: u32, breaks: u32) -> String {
        if self.pick(4) == 0 {
            return self.simple();
        }
        format!("{{ {} }}", self.list(depth, loops, breaks))
    }

    fn statement(&mut self, depth: u32, loops: u32, breaks: u32) -> String {
        let id = self.id();
        if depth == 0 || self.pick(3) == 0 {
            return match self.pick(8) {
                0 if breaks > 0 => "break;".to_string(),
                1 if loops > 0 => "continue;".to_string(),
                2 if breaks > 0 => "if (t()) break;".to_string(),
                3 if self.declares => format!("var u{id} = {id};"),
                4 => format!("{{ let a = {id}; a++; a += 2; }}"),
                5 => format!("{{ let a = {id}; a; let b = () => a; }}"),
                _ => self.simple(),
            };
        }
        let depth = depth - 1;
        match self.pick(8) {
            0 => format!("if (t()) {}", self.body(depth, loops, breaks)),
            1 | 2 => {
                let yes = self.body(depth, loops, breaks);
                format!("if (t()) {yes} else {}", self.body(depth, loops, breaks))
            }
            3 => format!("while (t()) {}", self.body(depth, loops + 1, breaks + 1)),
            4 => format!(
                "do {} while (t());",
                self.body(depth, loops + 1, breaks + 1)
            ),
            5 => {
                let body = self.list(depth, loops + 1, breaks + 1);
                format!("for (let i = 0; i < 4 && t(); i++) {{ {body} i; {body} }}")
            }
            6 => {
                let inner = self.list(depth, loops, breaks);
                format!("{{ let c = v + {id}; k(() => c++); {inner} c; }}")
            }
            _ => self.switch(depth, loops, breaks),
        }
    }

    fn switch(&mut self, depth: u32, loops: u32, breaks: u32) -> String {
        let default = self.pick(4);
        let calls = self.pick(4);
        let clauses: String = (0..self.pick(5) + 3)
            .map(|index| {
                let clause = self.list(depth, loops, breaks + 1);
                let other = self.list(depth, loops, breaks + 1);
                let extra = (default == index).then(|| format!("default: {other}"));
                // Enough literals in a row become a table, and a call in between splits it. The
                // texts never match the numbers that look the same.
                let test = match self.pick(4) {
                    kind if kind < calls => format!("w({index})"),
                    2 => format!("'{index}'"),
                    _ => index.to_string(),
                };
                format!("{} case {test}: {clause}", extra.unwrap_or_default())
            })
            .collect();
        format!("switch (r()) {{ {clauses} }}")
    }
}

const PROGRAM_SETUP: &str = "var seed, fuel, log, v, made; \
    function k(read) { made.push(read); return 0; } \
    function step() { seed = (seed * 75 + 74) % 65537; return seed; } \
    function t() { fuel--; return fuel > 0 && step() % 3 !== 0; } \
    function r() { var n = step() % 10; return n > 6 ? '' + (n - 5) : n; } \
    function w(n) { log += 'w' + n; return n; } \
    function f(n) { log += ',' + n; return n; }";

#[test]
fn random_programs_match_the_ast_compiler() {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    run_in(vm, PROGRAM_SETUP, false);
    let mut failures = Vec::new();
    // The gc_zeal build collects before every allocation, which makes each program slow, so
    // it runs fewer of them.
    let programs = if cfg!(feature = "gc_zeal") { 80 } else { 600 };
    for seed in 0..programs {
        let mut programs = Programs {
            state: seed * 7919 + 1,
            next: 0,
            declares: seed % 2 == 0,
        };
        let count = programs.pick(4) + 1;
        let body: String = (0..count).map(|_| programs.statement(3, 0, 0)).collect();
        let source = if programs.declares {
            format!("{body} function g{seed}() {{ return {seed}; }}")
        } else {
            format!("(function () {{ {body} }})(); 0")
        };
        let mut results = Vec::new();
        for single in [true, false] {
            let reset = format!("seed = {seed}; fuel = 40; log = ''; v = 0; made = [];");
            run_in(vm, &reset, false);
            let value = run_in(vm, &source, single);
            // Two calls of each function tell which of them share a variable.
            // They run after the program, when all of its blocks are gone.
            let calls = "made.concat(made).map((read) => read()).join()";
            let after = format!("log + '|' + v + '|' + {calls}");
            results.push((value, run_in(vm, &after, false)));
        }
        if results[0] != results[1] {
            failures.push(format!("{source}\n  {results:?}"));
        }
    }
    let count = failures.len();
    failures.truncate(4);
    assert!(failures.is_empty(), "{count} differ: {failures:#?}");
}

fn root_instructions(source: &str) -> usize {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let id = compile_in(vm, source, true);
    let body = vm.chunks.get(id).and_then(|chunk| chunk.as_resident());
    let code = &body.expect("resident chunk").code;
    let mut at = 0;
    let mut count = 0;
    while at < code.len() {
        at += instruction_words(code[at]);
        count += 1;
    }
    count
}

#[test]
fn loops_only_store_a_value_that_the_script_can_return() {
    let idle = "while (a()) { }";
    let base = root_instructions(&format!("{idle} 0;"));
    for (body, instructions) in [
        ("x = 1;", 2),
        // The update and the back edge share one instruction.
        // That fusion fails if a value is still copied out.
        ("let i = 0; i++;", 1),
        ("if (b) { x = 1; }", 4),
        ("switch (b) { case 1: x = 1; }", 4),
    ] {
        let source = format!("while (a()) {{ {body} }} 0;");
        assert_eq!(root_instructions(&source), base + instructions, "{body}");
    }
    let last = root_instructions(&idle.replace("{ }", "{ x = 1; }"));
    let repeated = root_instructions(&idle.replace("{ }", "{ x = 1; x = 2; }"));
    assert_eq!(repeated, last + 2, "only the last store in a list is kept");
}

#[test]
fn long_jumps_survive_moved_declarations_and_removed_stores() {
    let long = "s += 1;".repeat(300);
    let source = format!(
        "var s = 0; for (var i = 0; i < 3; i++) {{ if (i) {{ {long} s++; }} else {{ {long} }} \
         switch (i) {{ case 0: {long} case 1: {long} break; default: {long} }} }} \
         s; function after() {{}} var z = 1;"
    );
    assert_single(&[(&source, "i2102")]);
}

#[test]
fn unsupported_statements_bail_where_they_appear() {
    for source in [
        "1; try { 2; } finally { 3; }",
        "1; with ({}) { 2; }",
        "l: { 1; break l; }",
        "for (var k in {}) { k; }",
        "switch (1) { case 0: let q = 1; }",
        "switch (1) { case 0: function q() {} }",
        "switch (1) { default: default: }",
        "if (0) function f() {}",
        "if (0) let x = 1;",
        "if (0) class A {}",
        "{ function f() {} }",
        "x = 1; const x = 2;",
        "start(); function start() {}",
        "continue;",
        "switch (1) { case 1: continue; }",
    ] {
        assert_bails(source);
    }
}
