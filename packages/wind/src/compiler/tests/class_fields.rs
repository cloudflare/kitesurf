// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A class field takes the same fast path as a property of an object literal. Unlike a literal,
//! it can also meet an existing object, and then it still has to define and not assign.

use alloc::format;
use alloc::string::{String, ToString};

use crate::AtomTable;
use crate::Engine;
use crate::Heap;
use crate::compiler::bytecode::{ChunkArena, ChunkBody, ChunkFlags, Opcode, decode_op};
use crate::compiler::lazy_store::LazyPolicy;
use crate::compiler::{compile_script, verify_chunk};
use crate::parser::parse_script;
use crate::realm::RealmOptions;
use crate::value::ChunkId;

fn check(source: &str) {
    let source = format!("(() => {{ {source} }})()");
    let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

#[test]
fn fields_define_and_never_assign() {
    for source in [
        "let set = 0; class A { set x(v) { set++ } } class B extends A { x = 1 }
            const b = new B, c = new B; return set === 0 && b.x === 1 && Object.hasOwn(c, 'x')",
        "class A {} Object.defineProperty(A.prototype, 'x', { value: 0 }); class B extends A { x = 1 }
            return new B().x === 1 && new B().x === 1",
        "class A { constructor() { Object.defineProperty(this, 'x', { get() { return 0 }, configurable: true }) } }
            class B extends A { x = 1 } const d = Object.getOwnPropertyDescriptor(new B, 'x');
            return new B().x === 1 && d.value === 1 && d.writable && d.enumerable && d.configurable",
        "class A { constructor() { Object.defineProperty(this, 'x', { value: 0, configurable: true }) } }
            class B extends A { x = 1 } const d = Object.getOwnPropertyDescriptor(new B, 'x');
            return d.value === 1 && d.writable && d.enumerable",
        "class A { x = 1; x = 2; y = this.x; 'z z' = 3; [`w`] = 4 } const a = new A;
            return Object.keys(a).join() === 'x,y,z z,w' && a.x === 2 && a.y === 2 && a['z z'] === 3 && a.w === 4",
        "class A { b = 1; 1 = 'one'; a = 2; 0 = 'zero'; '2' = 'two' } const a = new A;
            return Object.keys(a).join() === '0,1,2,b,a' && a[1] === 'one' && a[2] === 'two'",
        "class A { __proto__ = 1; constructor2 = 2; toString = 3 } const a = new A;
            return Object.getPrototypeOf(a) === A.prototype && Object.keys(a).join() === '__proto__,constructor2,toString' && a.__proto__ === 1",
        "class A { f = () => {}; g = function () {}; h = class {}; i = (0, () => {}) } const a = new A;
            return [a.f.name, a.g.name, a.h.name, a.i.name].join() === 'f,g,h,'",
        "class A { a; b = undefined } const a = new A; return 'a' in a && a.a === undefined && Object.keys(a).length === 2",
    ] {
        check(source);
    }
}

#[test]
fn fields_follow_the_rules_of_a_returned_object() {
    for source in [
        "const seen = []; const target = {};
            const proxy = new Proxy(target, { defineProperty(t, k, d) { seen.push(k, d.value, d.enumerable); return Reflect.defineProperty(t, k, d) }, set() { seen.push('set') } });
            class A { constructor() { return proxy } } class B extends A { x = 1 } new B; new B;
            return seen.join() === 'x,1,true,x,1,true' && target.x === 1",
        "class A { constructor(o) { return o } } class B extends A { x = 1 } const out = [];
            for (const o of [Object.freeze({}), Object.preventExtensions({}), Object.freeze({ x: 0 }), Object.defineProperty({}, 'x', { value: 0, writable: true }),
                new Proxy({}, { defineProperty: () => false })])
                try { new B(o); out.push('defined') } catch (e) { out.push(e.name) }
            return out.join() === 'TypeError,TypeError,TypeError,TypeError,TypeError'",
        "class A { constructor(o) { return o } } class B extends A { x = 1; length = 5 } const out = [];
            for (const o of [{}, { x: 0 }, Object.create(null), () => 1, new Map, new B({}), { y: 1, x: 2 }]) { new B(o); out.push(o.x === 1 && o.length === 5) }
            return out.every(Boolean)",
        "class A { constructor(o) { return o } } class L extends A { length = 2 } const a = [1, 2, 3], errors = [];
            for (const make of [() => new L(a), () => new (class extends A { length = 'x' })(a)])
                try { make() } catch (e) { errors.push(e.name) }
            return a.length === 3 && errors.join() === 'TypeError,RangeError'",
        "class A { constructor(o) { return o } } class B extends A { lastIndex = 3 } const r = /a/g; let error;
            try { new B(r) } catch (e) { error = e.name } return error === 'TypeError' && r.lastIndex === 0",
        "class L extends Array { count = 1 } const l = new L; l.push(1); const m = new L;
            return l.count === 1 && l.length === 1 && m.length === 0 && Object.keys(m).join() === 'count'",
        "class E extends Error { code = 7; message = 'own' } const e = new E('given');
            return e.code === 7 && e.message === 'own' && e instanceof Error",
    ] {
        check(source);
    }
}

#[test]
fn static_fields_replace_the_properties_that_functions_create_late() {
    for source in [
        "class A { static name = 'own'; static length = 9; static x = 1 } return A.name === 'own' && A.length === 9 && A.x === 1",
        "class A { static x = 1; static y = this.x + 1; static z = () => this } return A.y === 2 && A.z() === A && Object.keys(A).join() === 'x,y,z'",
        "class A { static name() {} } class B { static name = 1 } class C {} return typeof A.name === 'function' && B.name === 1 && C.name === 'C'",
        "const make = () => class { static n = 1; static m = 2 }; const all = Array.from({ length: 5 }, make); return all.every((c) => c.n === 1 && c.m === 2)",
    ] {
        check(source);
    }
}

#[test]
fn instances_with_fields_share_a_shape() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class A { x = 1; y = 'a' } class B extends A { z = this.x + 1 }
             globalThis.first = new B; globalThis.second = new B; 0",
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let [first, second] = ["first", "second"].map(|name| {
        let atom = vm.atoms.intern(name);
        let value = vm.global_binding(atom).expect(name).value;
        vm.heap.shape_of(value.as_object().expect(name))
    });
    assert!(first.is_dynamic());
    assert_eq!(first, second);
}

fn eval_with(body: &str, force: bool) -> String {
    let options = RealmOptions {
        lazy: LazyPolicy {
            min_bytes: 0,
            force,
        },
        ..Default::default()
    };
    let source = format!("(() => {{ {body} }})()");
    let mut engine = Engine::with_options(options).expect("engine");
    engine
        .eval_script(&source)
        .unwrap_or_else(|error| error.to_string())
}

fn eval_both(body: &str) -> String {
    let eager = eval_with(body, false);
    let lazy = eval_with(body, true);
    assert_eq!(eager, lazy, "eager and lazy differ for {body}");
    eager
}

fn compile_resident(source: &str) -> ChunkArena {
    let mut atoms = AtomTable::with_known_names();
    let program = parse_script(source, &mut atoms, false).expect("parse");
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    compile_script(&program, &mut heap, &mut atoms, &mut chunks, false).expect("compile");
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) {
            verify_chunk(body).expect("verify");
        }
    }
    chunks
}

fn derived_ctor(chunks: &ChunkArena) -> &ChunkBody {
    (1..=chunks.len())
        .filter_map(|index| {
            let raw = core::num::NonZeroU32::new(index as u32)?;
            let body = chunks.get(ChunkId::new(raw))?.as_resident()?;
            body.flags.has(ChunkFlags::DERIVED_CTOR).then_some(body)
        })
        .next()
        .expect("derived constructor chunk")
}

fn has_opcode(body: &ChunkBody, op: Opcode) -> bool {
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == op {
            return true;
        }
        pc += crate::compiler::bytecode::decode::instruction_words(word);
    }
    false
}

fn run_on_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("thread")
}

#[test]
fn derived_constructor_fused_jumps_across_word_limit() {
    let ops = [
        ("<", Opcode::LtJmpFalse),
        ("<=", Opcode::LeJmpFalse),
        ("===", Opcode::EqJmpFalse),
    ];
    for (op_text, opcode) in ops {
        let compact_body = format!("{}{}", "super();".repeat(31), "t = 1;".repeat(3));
        let expanded_body = format!("{}{}", "super();".repeat(31), "t = 1;".repeat(4));
        for body_n in [compact_body.as_str(), expanded_body.as_str()] {
            let body = format!(
                "class A {{}} class B extends A {{ x = 1; constructor(a, b) {{ var t = 0; if (a {op_text} b) {{ {body_n} }} super(); this.t = t; this.end = 7; }} }} let o = new B(1, 0); return [o.x, o.t, o.end].join(',');"
            );
            assert_eq!(eval_both(&body), "1,0,7", "{op_text}");
        }
        for n in [31usize, 32, 45, 63, 64] {
            let body_n = "super();".repeat(n);
            let body = format!(
                "class A {{}} class B extends A {{ x = 1; constructor(a, b) {{ var t = 0; if (a {op_text} b) {{ {body_n} }} super(); this.t = t; this.end = 7; }} }} let o = new B(1, 0); return [o.x, o.t, o.end].join(',');"
            );
            assert_eq!(eval_both(&body), "1,0,7", "{op_text} n={n}");
        }
        let taken_args = if op_text == "===" { "(0, 0)" } else { "(0, 1)" };
        for pad in [123usize, 124] {
            let body_n = format!("super();{}", "t = 1;".repeat(pad));
            let body = format!(
                "class A {{}} class B extends A {{ x = 1; constructor(a, b) {{ var t = 0; if (a {op_text} b) {{ {body_n} }} else {{ super(); }} this.t = t; this.end = 7; }} }} let o = new B{taken_args}; return [o.x, o.t, o.end].join(',');"
            );
            assert_eq!(eval_both(&body), "1,1,7", "{op_text} pad={pad}");
        }
        for (body_n, compact) in [(&compact_body, true), (&expanded_body, false)] {
            let source = format!(
                "class A {{}} class B extends A {{ x = 1; constructor(a, b) {{ var t = 0; if (a {op_text} b) {{ {body_n} }} super(); this.t = t; this.end = 7; }} }}"
            );
            let chunks = compile_resident(&source);
            let ctor = derived_ctor(&chunks);
            if compact {
                assert!(has_opcode(ctor, opcode), "{op_text} compact");
                assert!(!has_opcode(ctor, Opcode::CmpJmp), "{op_text} compact");
            } else {
                assert!(has_opcode(ctor, Opcode::CmpJmp), "{op_text} expanded");
                assert!(!has_opcode(ctor, opcode), "{op_text} expanded");
            }
        }
    }
}

#[test]
fn derived_constructor_rel16_jumps_across_word_limit() {
    run_on_stack(|| {
        for (cond_text, call_args, opcode) in [
            ("cond", "(1, 0)", Opcode::JmpIfFalse),
            ("!cond", "(0, 1)", Opcode::JmpIfTrue),
        ] {
            for (k, compact) in [(32_727usize, true), (32_728usize, false)] {
                let body_n = format!("{}{}", "super();".repeat(10), "t = 1;".repeat(k));
                let class_src = format!(
                    "class A {{}} class B extends A {{ x = 1; constructor(a, b) {{ var t = 0; var cond = a < b; if ({cond_text}) {{ {body_n} }} super(); this.t = t; this.end = 7; }} }}"
                );
                let runtime_src = format!(
                    "(() => {{ {class_src} let o = new B{call_args}; return [o.x, o.t, o.end].join(','); }})()"
                );
                for force in [false, true] {
                    let options = RealmOptions {
                        lazy: LazyPolicy {
                            min_bytes: 0,
                            force,
                        },
                        ..Default::default()
                    };
                    let mut engine = Engine::with_options(options).expect("engine");
                    let got = engine
                        .eval_script(&runtime_src)
                        .unwrap_or_else(|error| error.to_string());
                    assert_eq!(got, "1,0,7", "{cond_text} k={k} force={force}");
                }
                let chunks = compile_resident(&class_src);
                let ctor = derived_ctor(&chunks);
                if compact {
                    assert!(!has_opcode(ctor, Opcode::Jmp), "{cond_text} k={k}");
                    assert!(has_opcode(ctor, opcode), "{cond_text} k={k}");
                } else {
                    assert!(has_opcode(ctor, Opcode::Jmp), "{cond_text} k={k}");
                }
            }
        }
    });
}

#[test]
fn derived_constructor_jump_in_middle_and_try_around_super() {
    for n in [20usize, 40, 45, 60] {
        let prefix = "t = t + 1;".repeat(150);
        let branch = "super();".repeat(n);
        let body = format!(
            "class A {{}} class B extends A {{ x = 1; constructor(a, b) {{ var t = 0; {prefix} if (a < b) {{ {branch} }} super(); this.t = t; }} }} let o = new B(1, 0); return [o.x, o.t].join(',');"
        );
        assert_eq!(eval_both(&body), "1,150", "n={n}");
    }
    let simple_try = "class A {} class B extends A { x = 1; constructor() { try { super(); throw new Error('after'); } catch (e) { this.msg = e.message; } } } let o = new B(); return String(o.x === 1 && o.msg === 'after');";
    assert_eq!(eval_both(simple_try), "true");
    let long_try = format!(
        "class A {{}} class B extends A {{ x = 1; constructor(a, b) {{ var t = 0; if (a < b) {{ try {{ super(); throw new Error('after'); }} catch (e) {{ this.msg = e.message; }} {} }} super(); this.t = t; this.end = 7; }} }} let o = new B(1, 0); return [o.x, o.t, o.end].join(',');",
        "super();".repeat(45)
    );
    assert_eq!(eval_both(&long_try), "1,0,7");
    let field_try = format!(
        "function fail() {{ throw new Error('field'); }} var caught = 'none'; class A {{}} class B extends A {{ x = fail(); constructor(a, b) {{ if (a < b) {{ {} }} try {{ super(); }} catch (e) {{ caught = e.message; }} }} }} new B(1, 0); return caught;",
        "super();".repeat(45)
    );
    assert_eq!(eval_both(&field_try), "field");
}

#[test]
fn constructor_field_init_forms_and_metadata() {
    let cases: &[(&str, &str)] = &[
        (
            "class A {} class B extends A { x = 1; constructor() { (() => super())() } } return new B().x",
            "1",
        ),
        (
            "class A {} class B extends A { x = 1; constructor() { eval('super()') } } return new B().x",
            "1",
        ),
        (
            "class A {} class B extends A { x = 1; constructor() { const s = super(); this.same = s === this && s.x === 1; } } return String(new B().same)",
            "true",
        ),
        (
            "var errs = []; class A {} class B extends A { x = 1; constructor() { for (let i = 0; i < 2; i++) { try { super(); } catch (e) { errs.push(e.name); } } } } new B(); return errs.join(',');",
            "ReferenceError",
        ),
        (
            "class A { constructor(v) { this.v = v; } } class B extends A { x = 1; constructor(flag) { flag ? super(1) : super(2); } } return [new B(true).v, new B(false).v, new B(true).x].join(',');",
            "1,2,1",
        ),
        (
            "var log = []; class A {} class B extends A { x = 1; constructor() { (log.push('a'), super(), log.push(this.x)); } } new B(); return log.join(',');",
            "a,1",
        ),
        (
            "class A {} class B extends A { x = 1; constructor(v = super()) { this.v = v === this; } } let b = new B(); return [b.x, b.v].join(',');",
            "1,true",
        ),
        (
            "var calls = 0; function key() { calls++; return 'k'; } class C { [key()] = 9; } let c = new C(); return [calls, c.k, new C().k].join(',');",
            "1,9,9",
        ),
        (
            "class A { constructor(v) { this.v = v; } } class B {} class C { x = 1; } class D extends A {} class E extends A { y = 2; } return [new B() instanceof B, new C().x, new D(3).v, new E(4).v, new E(4).y].join(',');",
            "true,1,3,4,2",
        ),
        (
            "class C { f = 5; constructor(a = this.f) { this.a = a; } } let c = new C(); return [c.f, c.a].join(',');",
            "5,5",
        ),
        (
            "class A {} class B extends A { x = 1; *g() { yield this.x; } async a() { return this.x + 1; } constructor() { super(); } } let b = new B(); return [...b.g()].join(',') + ',' + (b.a() instanceof Promise);",
            "1,true",
        ),
    ];
    for (body, expected) in cases {
        assert_eq!(eval_both(body), *expected, "{body}");
    }
    let branch = "super();".repeat(45);
    let private_case = format!(
        "class A {{}} class B extends A {{ #p = 1; #m() {{ return this.#p; }} x = 2; constructor(a, b) {{ if (a < b) {{ {branch} }} super(); this.v = this.#m(); }} }} let o = new B(1, 0); return [o.x, o.v].join(',');"
    );
    assert_eq!(eval_both(&private_case), "2,1");
    let class_text = "class B extends A {\n  x = 1;\n  constructor() { super(); }\n}";
    let to_string_source = format!("class A {{}}\n{class_text}\nreturn B.toString();");
    assert_eq!(eval_both(&to_string_source), class_text);
    let error_source = "class A {}\nclass B extends A {\n  x = 1;\n  constructor() {\n    super();\n    throw new Error('boom');\n  }\n}\nlet text = '';\ntry { new B(); } catch (e) { text = e.stack; }\nlet frame = text.split('\\n').find((line) => line.includes(':6:')) || text;\nreturn frame;";
    let frame = eval_both(error_source);
    assert!(frame.contains(":6:"), "{frame}");
}
