// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Random functions full of side effects, compiled eagerly and lazily by the AST compiler.

use super::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::value::ChunkId;
use crate::vm::Vm;
use crate::{DefaultHost, Realm};

fn show(vm: &Vm, value: Value) -> String {
    if let Some(int) = value.as_i32() {
        return format!("i{int}");
    }
    if value.is_f64() {
        return format!("f{:016x}", value.as_f64_unchecked().to_bits());
    }
    if let Some(flag) = value.as_bool() {
        return format!("b{flag}");
    }
    if value.is_undefined() {
        return "undefined".to_string();
    }
    if value.is_null() {
        return "null".to_string();
    }
    if let Some(id) = value.as_string() {
        return format!("s{}", vm.heap.strings.to_rust_string_lossy(id));
    }
    "other".to_string()
}

fn execute(vm: &mut Vm, id: ChunkId) -> String {
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    match vm.execute_chunk(id, this, &[], &mut DefaultHost) {
        Ok(value) => show(vm, value),
        Err(error) => format!("{:?}:{}", error.kind, error.message),
    }
}

const OPERATORS: [&str; 14] = [
    "+", "-", "*", "%", "&", "|", "^", ">>", "<", "<=", ">", "===", "!==", "==",
];
const LEAVES: [&str; 24] = [
    "a", "b", "i", "n", "a", "b", "0", "1", "7", "-1", "0.5", "1e21", "'1'", "'x'", "''", "true",
    "null", "o.x", "o.y", "l[i & 3]", "l.length", "a++", "--b", "n++",
];

/// Writes values as primary expressions, so they fit in everywhere. Long strings are cut before
/// a variable gets them, because a loop could double them otherwise.
struct Code {
    state: u32,
    next: u32,
    /// Also uses syntax that the single pass leaves to the AST compiler, whose two ways to
    /// compile a function are then the only ones to compare.
    all_syntax: bool,
}

impl Code {
    fn pick(&mut self, count: usize) -> usize {
        self.state = self
            .state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (self.state >> 16) as usize % count
    }

    fn one_of(&mut self, items: &[&'static str]) -> &'static str {
        items[self.pick(items.len())]
    }

    fn leaf(&mut self) -> &'static str {
        self.one_of(&LEAVES)
    }

    fn value(&mut self, depth: u32) -> String {
        if depth == 0 {
            return self.leaf().to_string();
        }
        let (x, y) = (self.value(depth - 1), self.value(depth - 1));
        let name = self.one_of(&["a", "b", "i"]);
        let leaf = self.leaf();
        match self.pick(if self.all_syntax { 23 } else { 17 }) {
            0..=2 => {
                let (first, second) = (self.one_of(&OPERATORS), self.one_of(&OPERATORS));
                let gap = self.one_of(&[" ", "\n"]);
                format!("({x}{gap}{first} {leaf} {second} {y})")
            }
            3 => format!("({name} = cut({x}))"),
            4 => {
                let logical = self.one_of(&["||", "&&", "??"]);
                format!("({name} = {} {logical} {leaf})", self.leaf())
            }
            5 => format!("({name} = {} ? {} : {leaf})", self.leaf(), self.leaf()),
            6 => format!("({name} {} {x})", self.one_of(&["-=", "|=", "*="])),
            7 => format!("({x} ? {y} : {leaf})"),
            8 => format!("({x}, {y})"),
            9 => format!("({x} {} {y})", self.one_of(&["||", "&&", "??"])),
            10 => format!("f({x}, {y})"),
            11 => format!("o.m({x})"),
            12 => format!("(o.x = {leaf} + (o = {}, 2))", self.one_of(&["p", "q"])),
            13 => format!("(l[n] = {} - n++)", self.one_of(&["1", "n", "f(n++)"])),
            14 => format!("(o[{}] = cut({x}))", self.one_of(&["'x'", "'z'", "i & 1"])),
            15 => format!("(() => {x})()"),
            16 => format!("({{ x: {x}, [{leaf}]: {y} }}).x"),
            17 => format!("`${{{x}}}:${{{y}}}`"),
            18 => format!("o?.m?.({x})"),
            19 => format!("({{ get x() {{ return {x}; }} }}).x"),
            20 => format!("(([c, d = {x}]) => c + d)([{y}])"),
            21 => format!("((...r) => r.length)({x}, ...[{y}, {leaf}])"),
            _ => format!("(([a, {{ x: b = {leaf} }}] = [cut({x}), {{}}]), b)"),
        }
    }

    fn list(&mut self, depth: u32) -> String {
        let count = self.pick(3) + 1;
        (0..count).map(|_| self.statement(depth)).collect()
    }

    fn statement(&mut self, depth: u32) -> String {
        self.next += 1;
        let id = self.next;
        let value = self.value(2);
        if depth == 0 {
            return match self.pick(5) {
                0 => format!("var w{id} = {value}, u{id} = w{id}; f(u{id});"),
                1 => format!("if ({value} === 7) return a\n- {};", self.leaf()),
                _ => format!("{value};"),
            };
        }
        let list = self.list(depth - 1);
        match self.pick(if self.all_syntax { 9 } else { 5 }) {
            0 => format!("if ({value}) {{ {list} }} else {{ {} }}", self.list(0)),
            1 => format!("for (var j{id} = 0; j{id} < 2; j{id}++) {{ {list} }}"),
            2 => format!(
                "for (let j = 0; j < 3; j++) {{ let t = {value}; h.push(() => [j, t++]); \
                 if ({}) continue; {list} }}",
                self.leaf()
            ),
            3 => format!(
                "switch ({}) {{ case {}: {list} break; default: {} }}",
                self.leaf(),
                self.leaf(),
                self.list(0)
            ),
            4 => format!("{{ const t = {value}; h.push(() => t); {list} }}"),
            5 => format!("try {{ {list} throw {value}; }} catch (e) {{ a = cut(e); }}"),
            6 => format!("try {{ {list} }} finally {{ {value}; }}"),
            7 => format!("for (const e of [1, {value}]) {{ h.push(() => e); {list} }}"),
            _ => format!(
                "s{id}: for (var j{id} of [1, 2]) {{ while (true) {{ let t = j{id}; \
                 h.push(() => t); {list} continue s{id}; }} }}"
            ),
        }
    }

    /// A captured variable has other shortcuts than one that nothing else can change. So only
    /// some of the functions have a getter that writes to one.
    fn function(&mut self) -> String {
        let getter = "Object.defineProperty(q, 'y', \
            { get: function () { log += 'y'; a = 4; return 3; } });";
        let getter = if self.pick(2) == 0 { getter } else { "" };
        let body: String = (0..3).map(|_| self.statement(2)).collect();
        format!(
            "String((function () {{ var a = 1, b = '2', i = 3, n = 0, l = [5], h = [], \
             q = {{ x: 1 }}, p = {{ x: 2 }}, o = q; \
             q.m = p.m = function (v) {{ log += 'm'; return v; }}; {getter} {body} \
             var calls = h.concat(h).map(function (read) {{ return read(); }}); \
             return [a, b, i, n, o === q, q.x, q.z, p.x, p.z, l, calls].join('|'); }})())"
        )
    }
}

const SETUP: &str = "var log; function f(v) { log += 'f'; return v; } \
    function cut(v) { return typeof v === 'string' ? v.slice(0, 8) : v; }";

fn run(vm: &mut Vm, id: ChunkId) -> String {
    let value = execute(vm, id);
    let log = vm.compile_script_deferred("log", None).expect("log");
    format!("{value} {}", execute(vm, log))
}

fn prepare(vm: &mut Vm) {
    let setup = vm.compile_script_deferred(SETUP, None).expect("setup");
    execute(vm, setup);
}

fn reset(vm: &mut Vm) {
    let reset = vm.compile_script_deferred("log = '';", None);
    execute(vm, reset.expect("reset"));
}

#[test]
fn random_functions_do_the_same_whatever_compiles_them() {
    let (mut early, mut late) = (Realm::new().expect("realm"), Realm::new().expect("realm"));
    let (early, late) = (&mut early.vm, &mut late.vm);
    late.enable_lazy_compilation_forced();
    prepare(early);
    prepare(late);
    let mut failures = Vec::new();
    // The gc_zeal build collects before every allocation, which makes each function slow, so
    // it runs fewer of them.
    let count = if cfg!(feature = "gc_zeal") { 20 } else { 600 };
    for seed in 0..count {
        let mut code = Code {
            state: seed * 7919 + 1,
            next: 0,
            all_syntax: seed % 2 == 1,
        };
        let source = code.function();
        let mut results = Vec::new();
        let program = parse_script(&source, &mut early.atoms, false).expect(&source);
        let id = compile_script(
            &program,
            &mut early.heap,
            &mut early.atoms,
            &mut early.chunks,
            false,
        );
        reset(early);
        results.push(("ast", run(early, id.expect(&source))));
        let id = late.compile_script_deferred(&source, None).expect(&source);
        reset(late);
        results.push(("late", run(late, id)));
        if results.iter().any(|(_, result)| *result != results[0].1) {
            failures.push(format!("{seed}: {source}\n  {results:#?}"));
        }
    }
    let different = failures.len();
    failures.truncate(3);
    assert!(failures.is_empty(), "{different} differ: {failures:#?}");
}
