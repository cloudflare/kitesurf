// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for deferred function stubs, snapshots, plans, and lazy-store reuse.

use std::collections::HashMap;

use super::*;
use crate::atom::AtomTable;
use crate::compiler::bytecode::ChunkBody;
use crate::compiler::lazy::{find_function_id, method_params_offset};
use crate::compiler::{compile_script, verify_chunk};
use crate::heap::Heap;
use crate::parser::ast::{FunctionKind, LazyBits};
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
    let mut store = LazyStore {
        policy,
        ..LazyStore::default()
    };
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
        .find_map(|(index, slot)| slot.as_ref().map(|_| index as u32))
    {
        cursor = id as usize + 1;
        let entry = store.entries[id as usize]
            .as_ref()
            .map(|entry| (**entry).clone())
            .expect("entry");
        let source_all = store.script_source(entry.script).expect("script source");
        let chunk = compile_lazy_entry(
            &mut store,
            &entry,
            &source_all,
            &mut heap,
            &mut atoms,
            &mut chunks,
        )
        .unwrap_or_else(|error| panic!("compile lazy entry {id}: {error}"));
        compiled.insert(id, (entry.span.source_start, entry.span.source_end, chunk));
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
        .flatten()
        .count()
}

fn any_plan_descs(source: &str, predicate: impl Fn(u32) -> bool) -> bool {
    let compiled = compile_lazy(source, force());
    compiled
        .store
        .entries
        .iter()
        .flatten()
        .any(|entry| predicate(entry.span.source_start) && !entry.plan.descs.is_empty())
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
        "function* g() { yield 1 }",
        "async function f() { return 1 }",
        "function f() { eval('1') }",
        "function f(o) { with (o) { } }",
        "function f() { class C { #x; m() { return this.#x } } }",
        "class C { constructor() { return 1 } }",
        "class C { async m() { return 1 } *g() { yield 2 } }",
    ] {
        assert_eq!(entry_count(source, force()), 0, "source {source}");
    }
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
        let entry = compiled.store.entries[0].clone().expect("entry");
        let source = compiled.store.script_source(entry.script).expect("source");
        compile_lazy_entry(
            &mut compiled.store,
            &entry,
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
    let source = format!(
        "function bad() {{ function good() {{ return 1 }} return {{ async m({params} q = 1) {{}} }} }}
         let seen = 0; function call() {{ try {{ bad() }} catch (error) {{ seen++ }} }}"
    );
    let mut realm = crate::realm::Realm::with_options(crate::realm::RealmOptions {
        lazy: force(),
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
        .find_map(|(index, slot)| {
            let entry = slot.as_ref()?;
            (entry.span.source_start == f_start).then_some(index as u32)
        })
        .expect("entry");
    let mut entry = (*compiled.store.entries[id as usize].as_ref().expect("entry")).clone();
    entry.plan = LazyPlan::default();
    let source_all = compiled.store.script_source(entry.script).expect("source");
    let error = compile_lazy_entry(
        &mut compiled.store,
        &entry,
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
            .flatten()
            .all(|entry| entry.plan.pairs.is_empty())
    );
    let source = "function outer(a) { \
                  return () => { return function () { return arguments.length } } }";
    let compiled = compile_lazy(source, force());
    assert!(
        compiled
            .store
            .entries
            .iter()
            .flatten()
            .all(|entry| entry.plan.pairs.is_empty())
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
        .find_map(|(index, slot)| slot.as_ref().map(|_| index as u32))
        .expect("entry");
    let entry = compiled.store.take_entry(entry_id).expect("take");
    compiled.store.free_entry(entry_id);
    let reused = compiled.store.add_entry(*entry);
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
        assert_eq!(
            lazy.realm().vm.lazy_run_stats(),
            (0, 0, 0),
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
    assert!(!root.body.is_empty());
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
                assert!(!func.body.is_empty());
            }
            Some("big") => {
                saw_big = true;
                assert!(func.lazy.has(LazyBits::PREPARSED));
                assert!(!func.lazy.has(LazyBits::NO_REFS));
                assert!(func.body.is_empty());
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
    assert_eq!((created, compiled), (3, 2));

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
