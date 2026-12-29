// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for lazy-entry preparsing of nested functions during late compilation.
//! Covers parse rules, execution parity across function kinds, and shared snapshots.

use std::sync::{Arc, Mutex};
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Engine;
use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::ChunkStorage;
use crate::compiler::lazy::{LazyCompilerSnapshot, find_function_id};
use crate::host::CodeStore as SwapStore;
use crate::parser::ast::{FunctionBody, LazyBits};
use crate::value::ChunkId;
use crate::vm::upvalue::closure_chunk_of_id;
use crate::vm::{SharedCodeStore, Vm};

fn atom_name(atoms: &AtomTable, atom: Atom) -> String {
    if atom.is_invalid() {
        return "<invalid>".to_owned();
    }
    atoms.resolve(atom).unwrap_or("<symbol>").to_owned()
}

fn canon_atoms(atoms: &AtomTable, list: &[Atom]) -> Vec<String> {
    list.iter().map(|&atom| atom_name(atoms, atom)).collect()
}

#[derive(Default)]
struct MemStore {
    entries: Mutex<Vec<Option<Vec<u8>>>>,
}

impl SwapStore for MemStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.lock().expect("entries");
        entries.push(Some(bytes.to_vec()));
        Some(entries.len() as u32)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.lock().expect("entries");
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        if offset + len > bytes.len() {
            return false;
        }
        out.clear();
        out.extend_from_slice(&bytes[offset..offset + len]);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        let mut entries = self.entries.lock().expect("entries");
        if let Some(slot) = entries.get_mut((key as usize).saturating_sub(1)) {
            *slot = None;
        }
    }
}

fn evict_all(vm: &mut Vm, store: &dyn SwapStore) {
    for raw in 1..=vm.chunks.len() as u32 {
        let Some(raw) = core::num::NonZeroU32::new(raw) else {
            continue;
        };
        let id = ChunkId::new(raw);
        if vm.chunks.is_builtin(id) {
            continue;
        }
        if vm.chunks.get(id).is_some_and(|c| c.as_resident().is_some()) {
            vm.evict_chunk(id, store).expect("evict");
        }
    }
}

fn lazy_snapshot(engine: &mut Engine, expr: &str) -> Arc<LazyCompilerSnapshot> {
    let value = engine.eval_value(expr).expect(expr);
    let object = value.as_object().expect("object");
    let vm = &engine.realm().vm;
    let chunk_id = closure_chunk_of_id(vm, object).expect("closure chunk");
    let chunk = vm.chunks.get(chunk_id).expect("chunk");
    let ChunkStorage::Lazy(lazy_id) = &chunk.storage else {
        panic!("{expr} is not lazy");
    };
    let entry = vm.lazy_store.entry(*lazy_id).expect("lazy entry");
    Arc::clone(
        vm.lazy_store
            .snapshot_of(*lazy_id, entry)
            .expect("compiler snapshot"),
    )
}

fn lazy_engine(threshold: u32) -> (Engine, Arc<MemStore>) {
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemStore::default());
    let shared: Arc<SharedCodeStore> = store.clone();
    let vm = &mut engine.realm_mut().vm;
    vm.enable_lazy_compilation(threshold);
    vm.set_code_store(shared);
    (engine, store)
}

fn is_read(body: FunctionBody<'_>) -> bool {
    matches!(body, FunctionBody::Stmts { stmts, .. } if !stmts.is_empty())
}

#[test]
fn parse_lazy_entry_rules_preparses_only_nested_functions_above_min_bytes() {
    let small_body = "x += 1; ".repeat(16);
    let large_body = "x += 1; ".repeat(80);
    let filler = "/* ".to_owned() + &"p".repeat(100 * 1024) + " */";
    let source = format!(
        "function outer(x) {{ {filler} \
         function small() {{ {small_body} return x; }} \
         function big() {{ {large_body} return x; }} \
         return [small, big]; }}"
    );
    let mut atoms = AtomTable::new();
    let rules = crate::parser::EvalRules {
        preparse_min_bytes: 512,
        ..Default::default()
    };
    let program =
        crate::parser::preparse::parse_lazy_entry_rules(&source, &mut atoms, false, rules)
            .expect("parse lazy entry");
    let root_id = find_function_id(&program).expect("outer fn");
    let root = &program.arena.functions[root_id.0 as usize];
    assert!(!root.lazy.has(LazyBits::PREPARSED));
    assert!(is_read(root.body(&program.arena)));
    let mut saw_small = false;
    let mut saw_big = false;
    for (idx, func) in program.arena.functions.iter().enumerate() {
        if idx == root_id.0 as usize {
            continue;
        }
        let name = func.name.map(|atom| atom_name(&atoms, atom));
        match name.as_deref() {
            Some("small") => {
                saw_small = true;
                assert!(!func.lazy.has(LazyBits::PREPARSED));
                assert!(is_read(func.body(&program.arena)));
            }
            Some("big") => {
                saw_big = true;
                assert!(func.lazy.has(LazyBits::PREPARSED));
                assert!(!func.lazy.has(LazyBits::NO_REFS));
                assert!(!is_read(func.body(&program.arena)));
                let refs = canon_atoms(&atoms, program.arena.names(func.free_refs));
                assert!(
                    refs.iter().any(|r| r == "x"),
                    "expected capture x in {refs:?}"
                );
            }
            other => panic!("unexpected function {other:?}"),
        }
    }
    assert!(saw_small && saw_big);
}

#[test]
fn large_deferred_function_preparses_nested_children_and_runs_captures() {
    let large_body = "total += 1; ".repeat(60);
    let small_body = "total += 2; ".repeat(10);
    let filler = "/* ".to_owned() + &"q".repeat(100 * 1024) + " */";
    let source = format!(
        "function outer(seed) {{ {filler} let total = seed; \
         function small() {{ {small_body} return total; }} \
         function big() {{ {large_body} return total; }} \
         function unused() {{ {large_body} return total; }} \
         return small() + '|' + big(); }} \
         outer(10)"
    );
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(512);
    // small adds 10 * 2 = 20 (total = 30), then big adds 60 * 1 = 60 (total = 90).
    // Created: outer, big, unused (3); compiled: outer and big (2); small stays eager.
    assert_eq!(engine.eval_script(&source).expect("eval"), "30|90");
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    let small_too = u64::from(cfg!(feature = "preparse_all"));
    assert_eq!((created, compiled), (3 + small_too, 2 + small_too));

    let mut forced = crate::Engine::new().expect("forced");
    forced.realm_mut().vm.enable_lazy_compilation_forced();
    // Under forced lazy compilation, small is also deferred and compiles on call (4, 3).
    // Captured lexical `total` still updates identically through the preparsed stubs.
    assert_eq!(forced.eval_script(&source).expect("eval forced"), "30|90");
    let (f_created, f_compiled, _) = forced.realm().vm.lazy_run_stats();
    assert_eq!((f_created, f_compiled), (4, 3));
}

#[test]
#[rustfmt::skip]
fn nested_preparse_free_names_and_execution_parity_across_all_kinds() {
    let cases: &[(&str, &str, &str, Option<&str>, &str)] = &[
        (
            "arrow_rest_d2",
            "((...v) => { const g = () => { return v.length + ':' + v.join(','); }; return g(); })",
            "const f = (...v) => { const g = () => { return v.length + ':' + v.join(','); }; return g(); }; f(1, 2)",
            None,
            "2:1,2",
        ),
        (
            "computed_method_d3",
            "((...v) => ({ [Symbol.iterator]() { let i = 0; return { next() { return i < v.length ? { value: v[i++], done: false } : { done: true }; } }; } }))",
            "const f = (...v) => ({ [Symbol.iterator]() { let i = 0; return { next() { return i < v.length ? { value: v[i++], done: false } : { done: true }; } }; } }); [...f(3, 4)].join(',')",
            None,
            "3,4",
        ),
        (
            "method_inner_d2",
            "({ m() { let i = 0; return { next() { return i < v.length ? v[i++] : 0; } }; } })",
            "const v = [5, 6]; const o = { m() { let i = 0; return { next() { return i < v.length ? v[i++] : 0; } }; } }; const it = o.m(); it.next() + ':' + it.next()",
            None,
            "5:6",
        ),
        (
            "arguments_arrow_d3",
            "function f(a) { const g = () => { const h = () => { return arguments.length + ':' + arguments[0] + ':' + a; }; return h(); }; return g(); }",
            "function f(a) { const g = () => { const h = () => { return arguments.length + ':' + arguments[0] + ':' + a; }; return h(); }; return g(); } f(7, 8)",
            None,
            "2:7:7",
        ),
        (
            "mapped_args_method_d2",
            "function f(a) { const o = { m() { a = 99; return a; } }; const before = arguments[0]; o.m(); return before + ':' + arguments[0]; }",
            "function f(a) { const o = { m() { a = 99; return a; } }; const before = arguments[0]; o.m(); return before + ':' + arguments[0]; } f(5)",
            None,
            "5:99",
        ),
        (
            "getter_arrow_d3",
            "function f(...v) { const o = { get val() { const g = () => { return v[0] + v[1]; }; return g(); } }; return o.val; }",
            "function f(...v) { const o = { get val() { const g = () => { return v[0] + v[1]; }; return g(); } }; return o.val; } f(10, 20)",
            None,
            "30",
        ),
        (
            "async_inner_d3",
            "function f(...v) { async function a() { function inner() { return v[0] + ':' + v.length; } return await inner(); } return a(); }",
            "let out = ''; function f(...v) { async function a() { function inner() { return v[0] + ':' + v.length; } return await inner(); } a().then(r => { out = r; }); } f(7, 8);",
            Some("out"),
            "7:2",
        ),
        (
            "generator_inner_d3",
            "function f(...v) { function* gen() { function inner() { return v[1]; } yield inner(); yield v.length; } return [...gen()].join(':'); }",
            "function f(...v) { function* gen() { function inner() { return v[1]; } yield inner(); yield v.length; } return [...gen()].join(':'); } f(4, 9)",
            None,
            "9:2",
        ),
        (
            "class_member_d4",
            "function f(...v) { class C { m() { return { n() { const a = () => { return v.join('-'); }; return a(); } }; } } return new C().m().n(); }",
            "function f(...v) { class C { m() { return { n() { const a = () => { return v.join('-'); }; return a(); } }; } } return new C().m().n(); } f('a', 'b', 'c')",
            None,
            "a-b-c",
        ),
        (
            "default_param_d3",
            "function f(...v) { function g(x = () => { return v[0] + v.length; }) { return x(); } return g(); }",
            "function f(...v) { function g(x = () => { return v[0] + v.length; }) { return x(); } return g(); } f(11, 22)",
            None,
            "13",
        ),
        (
            "computed_key_d4",
            "function f(...v) { const k = 'go'; const o = { [k]() { let n = 1; return { run() { const a = () => { return v[n] + n; }; return a(); } }; } }; return o.go().run(); }",
            "function f(...v) { const k = 'go'; const o = { [k]() { let n = 1; return { run() { const a = () => { return v[n] + n; }; return a(); } }; } }; return o.go().run(); } f(5, 6)",
            None,
            "7",
        ),
    ];
    for &(name, fn_src, run_src, read_expr, expected) in cases {
        let mut p_atoms = AtomTable::new();
        let mut f_atoms = AtomTable::new();
        let rules = crate::parser::EvalRules {
            preparse_min_bytes: 1,
            ..Default::default()
        };
        let prep =
            crate::parser::preparse::parse_lazy_entry_rules(fn_src, &mut p_atoms, false, rules)
                .expect(name);
        let full = crate::parser::parse_script_rules(
            fn_src,
            &mut f_atoms,
            false,
            crate::parser::EvalRules::default(),
        )
        .expect(name);
        let root_id = find_function_id(&prep).expect(name);
        assert!(!prep.arena.functions[root_id.0 as usize].lazy.has(LazyBits::PREPARSED), "{name}");
        let mut preparsed_count = 0usize;
        for pf in &prep.arena.functions {
            if !pf.lazy.has(LazyBits::PREPARSED) {
                continue;
            }
            preparsed_count += 1;
            assert!(!pf.lazy.has(LazyBits::NO_REFS), "{name}");
            let ff = full
                .arena
                .functions
                .iter()
                .find(|f| f.span == pf.span)
                .expect(name);
            let mut p_refs = canon_atoms(&p_atoms, prep.arena.names(pf.free_refs));
            let mut f_refs = canon_atoms(&f_atoms, full.arena.names(ff.free_refs));
            p_refs.sort();
            f_refs.sort();
            assert_eq!(p_refs, f_refs, "free_refs mismatch in {name}");
            assert_eq!(pf.mentions_arguments, ff.mentions_arguments, "args in {name}");
            assert_eq!(pf.mentions_new_target, ff.mentions_new_target, "new.target in {name}");
            assert_eq!(pf.mentions_super, ff.mentions_super, "super in {name}");
        }
        assert!(preparsed_count >= 1, "expected preparsed nested fn in {name}");
        let run_once = |forced: bool| -> String {
            let mut engine = crate::Engine::new().expect(name);
            if forced {
                engine.realm_mut().vm.enable_lazy_compilation_forced();
            } else {
                engine.realm_mut().vm.lazy_enabled = false;
            }
            let out = engine.eval_script(run_src).expect(name);
            match read_expr {
                Some(expr) => engine.eval_script(expr).expect(name),
                None => out,
            }
        };
        assert_eq!(run_once(false), expected, "eager {name}");
        assert_eq!(run_once(true), expected, "forced lazy {name}");
    }
    // Also exercise the shipped 512-byte threshold on a >= 96 KiB outer deferred function
    // capturing both a rest parameter and `arguments` from a >= 512 B preparsed child.
    let pad100k = "/* ".to_owned() + &"a".repeat(100 * 1024) + " */";
    let pad600 = "/* ".to_owned() + &"b".repeat(600) + " */";
    let real_page = format!(
        "function f(...v) {{ {pad100k} function g() {{ {pad600} return v.length + ':' + v[1]; }} return g(); }} \
         function h() {{ {pad100k} const g = () => {{ {pad600} return arguments.length + ':' + arguments[0]; }}; return g(); }} \
         f(10, 20) + '|' + h(30, 40)"
    );
    let mut engine = crate::Engine::new().expect("real_page");
    engine.realm_mut().vm.enable_lazy_compilation(512);
    assert_eq!(engine.eval_script(&real_page).expect("real_page"), "2:20|2:30");
}

#[test]
fn preparsed_nested_siblings_share_restored_parent_and_sibling_snapshots() {
    let pad100k = "/* ".to_owned() + &"a".repeat(100 * 1024) + " */";
    let pad600 = "/* ".to_owned() + &"b".repeat(600) + " */";
    let setup = format!(
        "function run() {{
           const G = 100;
           let shared = 7;
           function outer(a) {{
             {pad100k}
             let mid = a + 1;
             function h1() {{ {pad600} return G + shared + mid; }}
             function h2() {{ {pad600} shared += 3; return G + shared + mid; }}
             return [h1, h2];
           }}
           function outerSibling() {{ {pad600} return G + shared; }}
           globalThis.__outer = outer;
           globalThis.__sib = outerSibling;
           const [f1, f2] = outer(10);
           globalThis.__f1 = f1;
           globalThis.__f2 = f2;
           return 0;
         }}
         run()"
    );
    let (mut engine, store) = lazy_engine(512);
    assert_eq!(engine.eval_script(&setup).expect("setup"), "0");
    let f1 = lazy_snapshot(&mut engine, "globalThis.__f1");
    let f2 = lazy_snapshot(&mut engine, "globalThis.__f2");
    let sib = lazy_snapshot(&mut engine, "globalThis.__sib");
    assert!(Arc::ptr_eq(&f1, &f2));
    assert_eq!(f1.parents.len(), 3);
    assert_eq!(sib.parents.len(), 2);
    assert!(Arc::ptr_eq(&f1.parents[1], &sib.parents[1]));

    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(engine.eval_script("globalThis.__f1()").expect("f1"), "118");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(engine.eval_script("globalThis.__f2()").expect("f2"), "121");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(engine.eval_script("globalThis.__f1()").expect("f1"), "121");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(
        engine.eval_script("globalThis.__sib()").expect("sib"),
        "110"
    );

    let (mut engine, store) = lazy_engine(512);
    assert_eq!(engine.eval_script(&setup).expect("setup reverse"), "0");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(engine.eval_script("globalThis.__f2()").expect("f2"), "121");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(engine.eval_script("globalThis.__f1()").expect("f1"), "121");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(engine.eval_script("globalThis.__f2()").expect("f2"), "124");
    evict_all(&mut engine.realm_mut().vm, store.as_ref());
    assert_eq!(
        engine.eval_script("globalThis.__sib()").expect("sib"),
        "113"
    );
}
