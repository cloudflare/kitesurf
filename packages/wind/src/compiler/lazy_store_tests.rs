// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for deferred function stubs, snapshots, plans, and lazy-store reuse.
use std::collections::HashMap;
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;
use super::*;
use crate::atom::AtomTable;
use crate::compiler::bytecode::ChunkBody;
use crate::compiler::lazy::{find_function_id, method_params_offset};
use crate::compiler::{compile_script, verify_chunk};
use crate::heap::Heap;
use crate::parser::ast::{AstArena, FunctionKind, LazyBits};
use crate::parser::parse_script;
fn atom_name(atoms: &AtomTable, atom: Atom) -> String {
    if atom.is_invalid() {
        return "<invalid>".to_owned();
    }
    atoms.resolve(atom).unwrap_or("<symbol>").to_owned()
}
fn canon_consts(body: &ChunkBody, heap: &Heap) -> Vec<String> {
    body.consts
        .iter()
        .map(|value| {
            if let Some(id) = value.as_string() {
                format!("str:{}", heap.strings.to_rust_string_lossy(id))
            } else {
                format!("bits:{:016x}", value.to_bits())
            }
        })
        .collect()
}
fn canon_atoms(atoms: &AtomTable, list: &[Atom]) -> Vec<String> {
    list.iter().map(|&atom| atom_name(atoms, atom)).collect()
}
struct Side<'a> {
    atoms: &'a AtomTable,
    heap: &'a Heap,
}
fn body_of(chunks: &ChunkArena, id: ChunkId) -> &ChunkBody {
    chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("resident chunk")
}
fn compare_body(
    left: &ChunkBody,
    left_side: &Side<'_>,
    right: &ChunkBody,
    right_side: &Side<'_>,
    path: &str,
) -> Result<(), String> {
    if atom_name(left_side.atoms, left.name) != atom_name(right_side.atoms, right.name) {
        return Err(format!("{path}: name"));
    }
    if left.flags != right.flags {
        return Err(format!("{path}: flags"));
    }
    if left.param_count != right.param_count {
        return Err(format!("{path}: param_count"));
    }
    if left.length != right.length {
        return Err(format!("{path}: length"));
    }
    if left.max_regs != right.max_regs {
        return Err(format!("{path}: max_regs"));
    }
    if left.code != right.code {
        return Err(format!("{path}: code"));
    }
    if canon_consts(left, left_side.heap) != canon_consts(right, right_side.heap) {
        return Err(format!("{path}: consts"));
    }
    if canon_atoms(left_side.atoms, left.atoms()) != canon_atoms(right_side.atoms, right.atoms()) {
        return Err(format!("{path}: atoms"));
    }
    if left.ic_count() != right.ic_count() {
        return Err(format!("{path}: ics"));
    }
    for index in 0..left.ic_count() {
        let a = left
            .ic_atom(index)
            .map(|atom| atom_name(left_side.atoms, atom));
        let b = right
            .ic_atom(index)
            .map(|atom| atom_name(right_side.atoms, atom));
        if a != b {
            return Err(format!("{path}: ic {index}"));
        }
    }
    if left.upvalues != right.upvalues {
        return Err(format!("{path}: upvalues"));
    }
    if left.handlers() != right.handlers() {
        return Err(format!("{path}: handlers"));
    }
    if left.spans != right.spans || left.span_index() != right.span_index() {
        return Err(format!("{path}: spans"));
    }
    if left.source_span != right.source_span {
        return Err(format!("{path}: source_span"));
    }
    if left.expected_slots != right.expected_slots {
        return Err(format!("{path}: expected_slots"));
    }
    if left.ctor_samples != right.ctor_samples {
        return Err(format!("{path}: ctor_samples"));
    }
    if left.child_chunks().len() != right.child_chunks().len() {
        return Err(format!("{path}: child count"));
    }
    if left.const_arrays().len() != right.const_arrays().len()
        || !left
            .const_arrays()
            .iter()
            .zip(right.const_arrays())
            .all(|(a, b)| a.same(b))
    {
        return Err(format!("{path}: const_arrays"));
    }
    Ok(())
}
struct CompiledLazy {
    atoms: AtomTable,
    heap: Heap,
    chunks: ChunkArena,
    store: LazyStore,
    compiled: HashMap<u32, (u32, u32, ChunkId)>,
}
fn compile_lazy(source: &str, policy: LazyPolicy) -> CompiledLazy {
    compile_lazy_with(source, policy, false)
}
fn compile_lazy_with(source: &str, policy: LazyPolicy, allow_methods: bool) -> CompiledLazy {
    let mut atoms = AtomTable::new();
    let mut program = parse_script(source, &mut atoms, false).expect("lazy parse");
    if allow_methods {
        for func in &mut program.arena.functions {
            if func.kind == FunctionKind::Method {
                func.lazy.set(LazyBits::ALLOWED);
            }
        }
    }
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let mut store = LazyStore::default();
    store.policy = policy;
    let script = store.add_script(source_text_from_str(source));
    crate::compiler::compile_script_in_vm(
        &program,
        &mut heap,
        &mut atoms,
        &mut chunks,
        false,
        &mut store,
        script,
    )
    .expect("lazy compile");
    store.drop_empty_script(script);
    let mut compiled = HashMap::new();
    let mut cursor = 0usize;
    while let Some(id) = store
        .entries
        .iter()
        .enumerate()
        .skip(cursor)
        .find_map(|(index, entry)| entry.is_live().then_some(index as u32))
    {
        cursor = id as usize + 1;
        let entry = store.entries[id as usize];
        let script_id = store.script_of(id, &entry);
        let source_all = store.script_source(script_id).expect("script source");
        let taken = TakenLazyEntry {
            entry,
            overflow: store.overflow_clone(id),
        };
        let chunk = compile_lazy_entry(
            &mut store,
            &taken,
            &source_all,
            &mut heap,
            &mut atoms,
            &mut chunks,
        )
        .unwrap_or_else(|error| panic!("compile lazy entry {id}: {error}"));
        compiled.insert(id, (entry.source_start, entry.source_end, chunk));
    }
    CompiledLazy {
        atoms,
        heap,
        chunks,
        store,
        compiled,
    }
}
fn compile_eager(source: &str) -> (AtomTable, Heap, ChunkArena, ChunkId) {
    let mut atoms = AtomTable::new();
    let program = parse_script(source, &mut atoms, false).expect("eager parse");
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let root =
        compile_script(&program, &mut heap, &mut atoms, &mut chunks, false).expect("eager compile");
    (atoms, heap, chunks, root)
}
fn check_parity(source: &str, policy: LazyPolicy) {
    check_parity_with(source, policy, false);
}
fn check_parity_with(source: &str, policy: LazyPolicy, allow_methods: bool) {
    let lazy = compile_lazy_with(source, policy, allow_methods);
    let (eager_atoms, eager_heap, eager_chunks, _eager_root) = compile_eager(source);
    let eager_side = Side {
        atoms: &eager_atoms,
        heap: &eager_heap,
    };
    let lazy_side = Side {
        atoms: &lazy.atoms,
        heap: &lazy.heap,
    };
    let mut compared = 0usize;
    for (id, &(start, end, chunk_id)) in &lazy.compiled {
        let eager_body = (1..=eager_chunks.len())
            .filter_map(|index| {
                let raw = core::num::NonZeroU32::new(index as u32)?;
                let body = body_of(&eager_chunks, ChunkId::new(raw));
                (body.source_span.start == start && body.source_span.end == end).then_some(body)
            })
            .next()
            .unwrap_or_else(|| panic!("missing eager chunk for entry {id} {start}..{end}"));
        let lazy_body = body_of(&lazy.chunks, chunk_id);
        verify_chunk(lazy_body).expect("verify lazy chunk");
        if let Err(error) = compare_body(eager_body, &eager_side, lazy_body, &lazy_side, "entry") {
            panic!("parity failed for {source:?} entry {id}: {error}");
        }
        compared += 1;
    }
    assert!(compared > 0, "expected deferred entries for {source:?}");
}
fn force() -> LazyPolicy {
    LazyPolicy {
        min_bytes: 0,
        force: true,
    }
}
fn entry_count(source: &str, policy: LazyPolicy) -> usize {
    compile_lazy(source, policy)
        .store
        .entries
        .iter()
        .filter(|entry| entry.is_live())
        .count()
}
fn any_plan_descs(source: &str, predicate: impl Fn(u32) -> bool) -> bool {
    let compiled = compile_lazy(source, force());
    let store = &compiled.store;
    store
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.is_live())
        .any(|(index, entry)| {
            predicate(entry.source_start) && !store.plan_descs(index as u32).is_empty()
        })
}
#[test]
fn method_params_offset_finds_the_formal_parameter_list() {
    let cases = [
        ("foo(a, b) { return a + b }", "("),
        ("get x() { return 1 }", "("),
        ("set x(v) { this._x = v }", "("),
        ("static foo(a) { return a }", "("),
        ("\"str\"(a) { return a }", "("),
        ("#priv(a) { return a }", "("),
        ("[computed(1)](a) { return a }", "](a)"),
        ("[\"]\" /* ) */ + f('(')](a) { return a }", "](a)"),
        ("/* lead */ foo /* gap */ (a) { return a }", "(a)"),
    ];
    for (source, anchor) in cases {
        let expected = source.find(anchor).expect(anchor) + usize::from(anchor.starts_with(']'));
        assert_eq!(
            method_params_offset(source),
            Some(expected),
            "source {source}"
        );
    }
    for source in ["foo { }", "{ return 1 }", "[unclosed(a) { }", "foo]", ""] {
        assert_eq!(method_params_offset(source), None, "source {source}");
    }
}
#[test]
fn find_function_id_finds_object_methods() {
    let mut atoms = AtomTable::new();
    let program = parse_script("({ m(a) { return a } })", &mut atoms, false).expect("parse");
    let id = find_function_id(&program).expect("method id");
    let func = &program.arena.functions[id.0 as usize];
    assert_eq!(func.kind, FunctionKind::Method);
    assert_eq!(func.params.len, 1);
    let plain = parse_script("({ a: 1 })", &mut atoms, false).expect("parse");
    assert!(find_function_id(&plain).is_none());
}
#[test]
fn lazy_method_compilation_preserves_parity_and_text() {
    for source in [
        "class C { get x() { return 3 } static foo(a) { return a + 1 } }",
        "class C { set x(v) { this._x = v } }",
        "class B { get x() { return 1 } } class C extends B { m() { return () => super.x } }",
        "const o = { [\"m\" + 1](b) { return b } }",
        "const o = { \"str\"(a) { return a }, m(a, b = 2) { return a + b } }",
        "class C { async m(a) { return await a } *g(a) { yield a } async *ag(a) { yield await a } }",
        "const o = { async a(x) { return await x }, *g(x) { yield x }, async*ag(x) { yield await x } }",
    ] {
        check_parity_with(source, force(), true);
    }
}
#[test]
fn lazy_parity_matches_eager_for_representative_functions() {
    let cases = [
        "function f(a, b) { let s = a + b; for (let i = 0; i < 3; i++) s += i; return s }",
        "function f(a) { return [a, arguments.length, this] }",
        "function f(t = 1) { return function () { return t } }",
        "function f() { try { return 1 } catch (e) { return e } finally { } }",
        "let x = 7; function f() { return x + 1 }",
        "class B { get x() { return 3 } } class C extends B { m() { return () => super.x } }",
        "function f() { return () => new.target }",
        "const o = { a: 1 }; function f(o) { return o.a }",
        "var o = { f: function (a) { return a }, g: (a) => a }",
        "async function f(a) { return await a + 1 }",
        "function* g(a) { yield a; yield* [1, 2] }",
        "async function* ag(a) { for await (const x of a) yield x }",
        "const f = async (a) => { return await a }",
    ];
    for source in cases {
        check_parity(source, force());
    }
}
#[test]
fn lazy_policy_threshold_immediate_and_force() {
    let short = "function f() { return 1 }";
    assert_eq!(
        entry_count(
            short,
            LazyPolicy {
                min_bytes: 1000,
                force: false
            }
        ),
        0
    );
    assert_eq!(
        entry_count(
            short,
            LazyPolicy {
                min_bytes: u32::MAX,
                force: false
            }
        ),
        0
    );
    assert_eq!(
        entry_count(
            short,
            LazyPolicy {
                min_bytes: 0,
                force: false
            }
        ),
        1
    );
    assert_eq!(
        entry_count(
            short,
            LazyPolicy {
                min_bytes: u32::MAX,
                force: true
            }
        ),
        1
    );
    let immediate = "(function () { return 1 })()";
    assert_eq!(
        entry_count(
            immediate,
            LazyPolicy {
                min_bytes: 0,
                force: false
            }
        ),
        0
    );
    assert_eq!(entry_count(immediate, force()), 1);
    for source in [
        "function f() { eval('1') }",
        "function f(o) { with (o) { } }",
        "function f() { class C { #x; m() { return this.#x } } }",
    ] {
        assert_eq!(entry_count(source, force()), 0, "source {source}");
    }
    assert_eq!(entry_count("function* g() { yield 1 }", force()), 1);
    assert_eq!(entry_count("async function f() { return 1 }", force()), 1);
    assert_eq!(
        entry_count(
            "class C { async m() { return 1 } *g() { yield 2 } }",
            force()
        ),
        2
    );
    assert_eq!(
        entry_count("class C { constructor() { return 1 } }", force()),
        1
    );
    assert_eq!(
        entry_count("class C { m() { return 1 } get x() { return 2 } }", force()),
        2
    );
}
fn snapshot_bytes_of(source: &str) -> u64 {
    compile_lazy(source, force())
        .store
        .mem_stats()
        .snapshot_bytes
}
#[test]
fn snapshots_hold_only_the_names_a_function_mentions() {
    let siblings = |count: usize| -> String {
        let body =
            (0..count).map(|i| format!("const a{i} = {i}; function f{i}() {{ return a{i} }}"));
        format!("function all() {{ {} }}", body.collect::<String>())
    };
    let blocks = |count: usize| -> String {
        (0..count)
            .map(|i| format!("{{ const a{i} = {i}; function f{i}() {{ return a{i} }} }}"))
            .collect()
    };
    let nested = |count: usize| -> u64 {
        let mut compiled = compile_lazy(&siblings(count), force());
        let entry = compiled.store.entries[0];
        let script_id = compiled.store.script_of(0, &entry);
        let source = compiled.store.script_source(script_id).expect("source");
        let taken = TakenLazyEntry {
            entry,
            overflow: compiled.store.overflow_clone(0),
        };
        compile_lazy_entry(
            &mut compiled.store,
            &taken,
            &source,
            &mut compiled.heap,
            &mut compiled.atoms,
            &mut compiled.chunks,
        )
        .expect("compile");
        compiled.store.mem_stats().snapshot_bytes
    };
    for (small, large) in [
        (
            snapshot_bytes_of(&blocks(100)),
            snapshot_bytes_of(&blocks(400)),
        ),
        (nested(50), nested(200)),
    ] {
        assert!(small > 0 && large < small * 5, "{small} -> {large}");
    }
}
#[test]
fn a_failed_compilation_leaves_nothing_behind() {
    let params: String = (0..300).map(|i| format!("p{i},")).collect();
    let pad = " ".repeat(64);
    let source = format!(
        "function bad() {{ function good() {{ {pad} return 1 }} \
         return (function({params} q = 1) {{}})() }}
         let seen = 0; function call() {{ try {{ bad() }} catch (e) {{ seen++ }} }}"
    );
    let mut realm = crate::realm::Realm::with_options(crate::realm::RealmOptions {
        lazy: LazyPolicy {
            min_bytes: 64,
            force: false,
        },
        ..Default::default()
    })
    .expect("realm");
    let mut run = |source: &str| {
        let value = realm
            .eval_value(source, &mut crate::DefaultHost)
            .expect(source);
        (
            value.as_i32(),
            realm.vm.chunks.len(),
            realm.vm.lazy_store.mem_stats().live_entries,
        )
    };
    run(&source);
    let (seen, chunks, entries) = run("call(); seen");
    assert_eq!(seen, Some(1));
    let (seen, more_chunks, more_entries) = run("for (let i = 0; i < 50; i++) call(); seen");
    assert_eq!(seen, Some(51));
    assert!(more_chunks <= chunks + 2, "{chunks} -> {more_chunks}");
    assert_eq!(more_entries, entries);
}
#[test]
fn lazy_compiles_and_nested_eval_reuse_a_clean_scratch_ast_arena() {
    let source = "function make(n) { function inner() { return eval('n + 1') } \
                  return inner() } make(1) + make(2) + make(3)";
    let mut atoms = AtomTable::new();
    let mut arena = AstArena::new();
    let mut first_shape = None;
    for _ in 0..3 {
        let addr = arena.addr();
        let mut refs = None;
        let program = crate::parser::parse_script_rules_with_scratch(
            source,
            &mut atoms,
            false,
            crate::parser::EvalRules::default(),
            Some(std::mem::take(&mut arena)),
            &mut refs,
        )
        .expect("parse");
        let shape = (
            program.arena.exprs.len(),
            program.arena.stmts.len(),
            program.arena.functions.len(),
        );
        match first_shape {
            Some(first) => assert_eq!(shape, first, "stale AST nodes changed parse shape"),
            None => first_shape = Some(shape),
        }
        arena = program.arena;
        assert_eq!(arena.addr(), addr, "arena reallocated between parses");
        arena.clear();
        assert_eq!(arena.exprs.len(), 0, "stale expression node left");
        assert_eq!(arena.stmts.len(), 0, "stale statement node left");
        assert_eq!(arena.strings.storage_lens(), (0, 0, 0), "stale string left");
    }
    let mut realm = crate::realm::Realm::with_options(crate::realm::RealmOptions {
        lazy: force(),
        ..Default::default()
    })
    .expect("realm");
    let expected = crate::eval_fresh_with_options(
        source,
        crate::realm::RealmOptions {
            lazy: force(),
            ..Default::default()
        },
    )
    .expect(source);
    assert_eq!(expected, "9");
    for _ in 0..4 {
        let value = realm
            .eval_value(source, &mut crate::DefaultHost)
            .expect(source);
        assert_eq!(value.as_i32(), Some(9));
        if let Some((exprs, stmts, _)) = realm.vm.chunks.scratch_ast_stats() {
            assert_eq!((exprs, stmts), (0, 0), "stale AST nodes in scratch arena");
        }
    }
}
#[test]
fn eval_in_parentheses_sees_the_variables_around_it() {
    for call in ["(eval)", "((eval))"] {
        let source = format!(
            "function outer(x) {{ function f() {{ return {call}('x') + {call}('arguments.length') }} return f(1, 2) }} String(outer(5))"
        );
        let mut engine = crate::Engine::with_options(crate::realm::RealmOptions {
            lazy: force(),
            ..Default::default()
        })
        .expect("engine");
        assert_eq!(engine.eval_script(&source).expect(&source), "7");
        assert_eq!(crate::eval_fresh(&source).expect(&source), "7");
    }
}
#[test]
fn lazy_plans_capture_outer_bindings_transitively() {
    let source = "function root() { let x = 1; function outer() { function mid() { return x } return mid } return outer }";
    let outer = source.find("function outer").unwrap() as u32;
    let mid = source.find("function mid").unwrap() as u32;
    assert!(any_plan_descs(source, |start| start == outer));
    assert!(any_plan_descs(source, |start| start == mid));
    let arrow = "function f() { return () => this }";
    assert!(any_plan_descs(arrow, |start| start > 0));
    let new_target = "function f() { return () => new.target }";
    assert!(any_plan_descs(new_target, |start| start > 0));
    let super_arrow =
        "class B { get x() { return 2 } } class C extends B { m() { return () => super.x } }";
    assert!(any_plan_descs(super_arrow, |_| true));
}
#[test]
fn lazy_plan_miss_is_reported() {
    let source = "function root() { let x = 1; function f() { return x } return f }";
    let mut compiled = compile_lazy(source, force());
    let f_start = source.find("function f()").unwrap() as u32;
    let id = compiled
        .store
        .entries
        .iter()
        .enumerate()
        .find_map(|(index, entry)| {
            (entry.is_live() && entry.source_start == f_start).then_some(index as u32)
        })
        .expect("entry");
    compiled.store.set_plan_len(id, 0);
    let entry = compiled.store.entries[id as usize];
    let script_id = compiled.store.script_of(id, &entry);
    let source_all = compiled.store.script_source(script_id).expect("source");
    let taken = TakenLazyEntry {
        entry,
        overflow: compiled.store.overflow_clone(id),
    };
    let error = compile_lazy_entry(
        &mut compiled.store,
        &taken,
        &source_all,
        &mut compiled.heap,
        &mut compiled.atoms,
        &mut compiled.chunks,
    )
    .expect_err("missing plan");
    assert_eq!(error.message, "lazy upvalue plan missed capture");
}
#[test]
fn lazy_plans_skip_shadowed_locals_and_nested_arguments() {
    let source = "function outer(param) { var local = 1; \
                  function inner(param) { \
                    for (let loop = 0; loop < 1; loop++) { \
                      let local = 2; return param + local + loop \
                    } \
                  } return inner }";
    let compiled = compile_lazy(source, force());
    assert!(
        compiled
            .store
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.is_live())
            .all(|(index, entry)| compiled.store.plan_len_of(index as u32, entry) == 0)
    );
    let source = "function outer(a) { \
                  return () => { return function () { return arguments.length } } }";
    let compiled = compile_lazy(source, force());
    assert!(
        compiled
            .store
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.is_live())
            .all(|(index, entry)| compiled.store.plan_len_of(index as u32, entry) == 0)
    );
}
#[test]
fn lazy_store_reuses_released_entry_and_script_slots() {
    let source = "function f() { return 1 }";
    let mut compiled = compile_lazy(source, force());
    let entry_id = compiled
        .store
        .entries
        .iter()
        .enumerate()
        .find_map(|(index, entry)| entry.is_live().then_some(index as u32))
        .expect("entry");
    let taken = compiled.store.take_entry(entry_id).expect("take");
    let new = NewLazyEntry {
        script: taken.script(),
        source_start: taken.entry.source_start,
        source_end: taken.entry.source_end,
        name: Atom::INVALID,
        compiler: None,
        plan_start: 0,
        plan_len: 0,
        chunk_flags: taken.entry.chunk_flags(),
        ctx_bits: crate::compiler::lazy_table::kind_code(taken.entry.kind()) << 15,
        length: taken.length(),
        priv_idx: 0,
    };
    compiled.store.free_entry(entry_id);
    let (reused, _) = compiled.store.add_entry(new);
    assert_eq!(reused, entry_id);
}
#[test]
fn lazy_compiled_chunks_verify_and_stubs_are_untouched() {
    let source = "function outer() { return function inner() { return 1 } }";
    let compiled = compile_lazy(source, force());
    let stub = (1..=compiled.chunks.len())
        .filter_map(|index| {
            let raw = core::num::NonZeroU32::new(index as u32)?;
            let id = ChunkId::new(raw);
            let chunk = compiled.chunks.get(id)?;
            (chunk.as_resident().is_none()
                && matches!(
                    chunk.storage,
                    crate::compiler::bytecode::ChunkStorage::Lazy(_)
                ))
            .then_some(id)
        })
        .next()
        .expect("stub chunk");
    assert!(matches!(
        compiled.chunks.get(stub).expect("chunk").storage,
        crate::compiler::bytecode::ChunkStorage::Lazy(_)
    ));
    for &(start, end, chunk) in compiled.compiled.values() {
        let body = body_of(&compiled.chunks, chunk);
        verify_chunk(body).expect("verified");
        assert_eq!(body.source_span.start, start);
        assert_eq!(body.source_span.end, end);
    }
}
#[test]
fn immediate_call_apply_bind_and_sequence_compile_eagerly() {
    let cases = [
        (
            "(function(a){ return [this.x, a, String(arguments.callee).startsWith('function(a)')].join('|') }).call({ x: 3 }, 4)",
            "3|4|true",
        ),
        ("(function(a, b){ return a + b }).apply(null, [5, 6])", "11"),
        ("(function(a, b){ return a + b }).bind(null, 2)(3)", "5"),
        ("(0, function(a){ return a * 2 })(7)", "14"),
        (
            "(function(r, f){ return f(4) }).call(this, this, function(v){ return v + 3 })",
            "7",
        ),
        (
            "(function(r, f){ return f(4) }).bind(this, this, function(v){ return v + 3 })()",
            "7",
        ),
    ];
    for (source, expected) in cases {
        let mut eager = crate::Engine::new().expect("eager");
        assert_eq!(eager.eval_script(source).expect(source), expected);
        let mut lazy = crate::Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation(0);
        assert_eq!(lazy.eval_script(source).expect(source), expected);
        assert!(
            cfg!(feature = "preparse_all") || lazy.realm().vm.lazy_run_stats() == (0, 0, 0),
            "source {source}"
        );
    }
    for source in [
        "var f = (function(){ return 1 }).bind(null); 0",
        "var g = (function(){ return 1 }).toString(); 0",
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation(0);
        engine.eval_script(source).expect(source);
        let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
        assert_eq!((created, compiled), (1, 0), "source {source}");
    }
}
#[test]
fn reserved_script_defers_and_preserves_to_string() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let source = "function deferred(x) { return x + 1 } deferred(41) + '|' + deferred.toString()";
    let result = engine.eval_script(source).expect("eval");
    assert_eq!(result, "42|function deferred(x) { return x + 1 }");
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(created >= 1 && compiled >= 1);
}
#[test]
fn lazy_chunk_metadata_and_binding_work_without_compiling() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let pad = "/* pad */ ".repeat(600);
    let setup = format!(
        "const named = function(a, b) {{ return a + b; }};
const arrow = (x, y = 1) => x + y;
function plain(a, b, c) {{ return a + b + c; }}
const bound = plain.bind(null, 10);
const dyn = new Function('p', '{pad} return p + 1');
[
  named.name, named.length, typeof named.prototype,
  arrow.name, arrow.length, typeof arrow.prototype,
  plain.name, plain.length, bound.name, bound.length,
  dyn.name, dyn.length,
  named.toString().includes('a + b'),
  dyn.toString().includes('function anonymous(p'),
].join('|')"
    );
    assert_eq!(
        engine.eval_script(&setup).expect("meta"),
        "named|2|object|arrow|1|undefined|plain|3|bound plain|2|anonymous|1|true|true"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(created >= 4, "created {created}");
    assert_eq!(compiled, 0, "metadata queries must not compile stubs");
    assert_eq!(
        engine
            .eval_script("[named(2, 3), arrow(4), bound(20, 30), dyn(6)].join(',')")
            .expect("call"),
        "5,5,60,7"
    );
    assert!(engine.realm().vm.lazy_run_stats().1 >= 4);
}
#[test]
fn lazy_stub_captures_local_and_nested_upvalues_without_push_func() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let nested = "function outer(a) {\n\
       let b = a + 1;\n\
       function mid(c) {\n\
         let d = c + 2;\n\
         function leaf(x) { return a + a + b + d + x; }\n\
         return leaf;\n\
       }\n\
       return mid(10)(5);\n\
     }\n\
     outer(3)";
    assert_eq!(engine.eval_script(nested).expect("nested"), "27");
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let methods = "class C {\n\
       /* c */ getWorldMatrix(x) { return x + 1; }\n\
       async /* c */ loadData(x) { return x + 2; }\n\
       get /* c */ size() { return 42; }\n\
     }\n\
     const c = new C();\n\
     c.getWorldMatrix(4) + \",\" + c.size";
    assert_eq!(engine.eval_script(methods).expect("methods"), "5,42");
    assert_eq!(
        method_params_offset("/* c */ getWorldMatrix(x) { return x; }"),
        Some(22)
    );
    assert_eq!(
        method_params_offset("get /* c */ size() { return 1; }"),
        Some(16)
    );
}
#[test]
fn lazy_store_trim_compacts_dead_plans_and_reuses_slots() {
    let mut store = LazyStore::default();
    let script = store.add_script(source_text_from_str("x"));
    let mut expected = Vec::new();
    for i in 0..2_000u32 {
        let ids = [i, i + 1];
        let descs = [
            UpvalueDesc {
                is_local: true,
                index: (i % 256) as u16,
            },
            UpvalueDesc {
                is_local: false,
                index: 1,
            },
        ];
        let (plan_start, plan_len) = store.push_plan(&ids, &descs);
        let entry = NewLazyEntry {
            script,
            source_start: i,
            source_end: i + 1,
            name: Atom::INVALID,
            compiler: None,
            plan_start,
            plan_len,
            chunk_flags: 0,
            ctx_bits: 0,
            length: 0,
            priv_idx: 0,
        };
        let (id, _) = store.add_entry(entry);
        assert_eq!(id, i);
        expected.push((ids, descs));
    }
    let before = store.live_bytes();
    for id in 0..1_500 {
        store.forget(id);
    }
    store.trim();
    assert!(store.live_bytes() < before);
    for (id, (ids, descs)) in expected.iter().enumerate().skip(1_500) {
        let entry = *store.entry(id as u32).expect("surviving entry");
        let taken = TakenLazyEntry {
            entry,
            overflow: store.overflow_clone(id as u32),
        };
        assert_eq!(store.plan_descs(id as u32), &descs[..]);
        let plan = store.plan_for_taken(&taken);
        let pairs: Vec<(u32, u16)> = ids
            .iter()
            .enumerate()
            .map(|(index, &id)| (id, index as u16))
            .collect();
        assert_eq!(plan.pairs, pairs);
        assert_eq!(plan.descs, descs[..].to_vec());
    }
    for id in 1_500..2_000 {
        store.forget(id);
    }
    store.trim();
    assert_eq!(store.live_bytes(), 0);
}
#[test]
fn large_script_defers_only_snapshot_free_short_functions() {
    let prefix = " ".repeat(crate::parser::preparse::MIN_PREPARSE_SOURCE);
    let body = "\
        function shortPlain(x) { return x + 1; }\n\
        const shortArrow = (x) => x * 2;\n\
        const o = { _v: 5, get v() { return this._v; }, set v(x) { this._v = x; } };\n\
        let captured = 10;\n\
        const makeCap = (function () {\n\
            let local = 3;\n\
            return {\n\
                cap() { return local + captured; },\n\
                free() { return this._k; },\n\
            };\n\
        })();\n\
        makeCap._k = 9;\n\
        0";
    let large = format!("{prefix}\n{body}");
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .realm_mut()
        .vm
        .enable_lazy_compilation(crate::vm::Vm::DEFAULT_LAZY_MIN_BYTES);
    engine.eval_script(&large).expect("large setup");
    let chunk_of = |engine: &mut crate::Engine, expr: &str| {
        let id = engine
            .eval_value(expr)
            .expect(expr)
            .as_object()
            .expect(expr);
        crate::vm::upvalue::closure_chunk_of_id(&engine.realm().vm, id).expect(expr)
    };
    let lazy_chunks = [
        chunk_of(&mut engine, "shortPlain"),
        chunk_of(&mut engine, "shortArrow"),
        chunk_of(&mut engine, "makeCap.free"),
        chunk_of(&mut engine, "Object.getOwnPropertyDescriptor(o, 'v').get"),
        chunk_of(&mut engine, "Object.getOwnPropertyDescriptor(o, 'v').set"),
    ];
    for chunk in lazy_chunks {
        let vm = &engine.realm().vm;
        let crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) =
            &vm.chunks.get(chunk).expect("chunk").storage
        else {
            panic!("expected short snapshot-free function to be lazy");
        };
        if !cfg!(feature = "preparse_all") {
            let entry = vm.lazy_store.entry(*lazy_id).expect("lazy entry");
            assert!(vm.lazy_store.snapshot_of(*lazy_id, entry).is_none());
            assert_eq!(vm.lazy_store.plan_len_of(*lazy_id, entry), 0);
        }
    }
    if !cfg!(feature = "preparse_all") {
        let cap_chunk = chunk_of(&mut engine, "makeCap.cap");
        assert!(matches!(
            engine
                .realm()
                .vm
                .chunks
                .get(cap_chunk)
                .expect("cap")
                .storage,
            crate::compiler::bytecode::ChunkStorage::Resident(_)
        ));
        let mut small_engine = crate::Engine::new().expect("small");
        small_engine
            .realm_mut()
            .vm
            .enable_lazy_compilation(crate::vm::Vm::DEFAULT_LAZY_MIN_BYTES);
        small_engine.eval_script(body).expect("small setup");
        let small_chunk = chunk_of(&mut small_engine, "shortPlain");
        assert!(matches!(
            small_engine
                .realm()
                .vm
                .chunks
                .get(small_chunk)
                .expect("small chunk")
                .storage,
            crate::compiler::bytecode::ChunkStorage::Resident(_)
        ));
        let mut high_engine = crate::Engine::new().expect("high");
        high_engine.realm_mut().vm.enable_lazy_compilation(1000);
        high_engine.eval_script(&large).expect("high setup");
        let high_chunk = chunk_of(&mut high_engine, "shortPlain");
        assert!(matches!(
            high_engine
                .realm()
                .vm
                .chunks
                .get(high_chunk)
                .expect("high chunk")
                .storage,
            crate::compiler::bytecode::ChunkStorage::Resident(_)
        ));
    }
    let out = engine
        .eval_script(concat!(
            "o.v = 11; [shortPlain(4), shortArrow(6), o.v, ",
            "makeCap.cap(), makeCap.free()].join(',')"
        ))
        .expect("run");
    assert_eq!(out, "5,12,11,13,9");
    for chunk in lazy_chunks {
        assert!(matches!(
            engine.realm().vm.chunks.get(chunk).expect("chunk").storage,
            crate::compiler::bytecode::ChunkStorage::Resident(_)
        ));
    }
}
#[test]
fn lazy_ctor_with_fields_matches_eager() {
    check_parity_with(
        "class B { x = 1; constructor(a = this.x) { this.a = a; } }",
        force(),
        true,
    );
    let branch = "super();".repeat(45);
    check_parity_with(
        &format!(
            "class A {{}} class B extends A {{ x = 1; constructor(a, b) {{ if (a < b) {{ {branch} }} super(); }} }}"
        ),
        force(),
        true,
    );
}
#[test]
#[rustfmt::skip]
fn lazy_entry_overflow_for_length_plan_script_and_privates() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let params: Vec<_> = (0..70).map(|i| format!("p{i}")).collect();
    let params = params.join(",");
    let mut args = vec!["0"; 70];
    args[0] = "1";
    args[69] = "41";
    let args = args.join(",");
    let src = format!(
        "function many({params}) {{ return p0 + p69; }} \
         [many.length, many.name, many({args}), many.length].join('|')"
    );
    assert_eq!(engine.eval_script(&src).expect("length"), "70|many|42|70");
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let decls: Vec<_> = (0..66).map(|i| format!("let v{i} = {i};")).collect();
    let decls = decls.join(" ");
    let sum: Vec<_> = (0..66).map(|i| format!("v{i}")).collect();
    let sum = sum.join("+");
    let src = format!(
        "function outer() {{ {decls} return function sum() {{ return {sum}; }}; }} \
         var f = outer(); [f.name, f()].join('|')"
    );
    assert_eq!(engine.eval_script(&src).expect("plan"), "sum|2145");
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let src = "class Box { #v = 10; add(d) { return this.#v + d; } } \
               [Box.prototype.add.length, new Box().add(5), \
                Box.toString().startsWith('class Box')].join('|')";
    assert_eq!(engine.eval_script(src).expect("privates"), "1|15|true");
    let mut store = LazyStore::default();
    store.scripts.resize(usize::from(OVERFLOW_SCRIPT), None);
    let script = store.add_script(source_text_from_str("function f() {}"));
    assert_eq!(script, u32::from(OVERFLOW_SCRIPT));
    let new = NewLazyEntry {
        script, source_start: 0, source_end: 15, name: Atom::INVALID, compiler: None,
        plan_start: 0, plan_len: 0, chunk_flags: 0, ctx_bits: 0, length: 70, priv_idx: 0,
    };
    let (id, _) = store.add_entry(new);
    assert_eq!(store.script_of(id, store.entry(id).unwrap()), script);
    assert_eq!(store.length_of(id, store.entry(id).unwrap()), 70);
    let taken = store.take_entry(id).expect("take");
    assert_eq!(taken.script(), script);
    assert_eq!(taken.length(), 70);
    store.restore_entry(id, taken);
    assert!(store.entry(id).is_some());
    assert_eq!(store.script_of(id, store.entry(id).unwrap()), script);
    store.forget(id);
    assert!(store.entry(id).is_none());
    assert!(store.scripts[script as usize].is_none());
    store.trim();
    assert!(store.overflow.is_empty());
    assert_eq!(store.overflow.capacity(), 0);
}
