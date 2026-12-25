// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parser metadata recorded for lazy function compilation.

use super::parse_program;
use crate::atom::AtomTable;
use crate::parser::ast::{FunctionAst, LazyBits, Program};
use crate::parser::parse_script_with_lazy;

fn refs(program: &Program, func: &FunctionAst, atoms: &AtomTable) -> Vec<String> {
    let names = program.arena.names(func.free_refs);
    names
        .iter()
        .filter_map(|&atom| atoms.resolve(atom).map(str::to_owned))
        .collect()
}

fn by_name<'a>(program: &'a Program, atoms: &AtomTable, name: &str) -> &'a FunctionAst {
    let mut found = None;
    for func in &program.arena.functions {
        if func
            .name
            .is_some_and(|atom| atoms.resolve(atom) == Some(name))
        {
            if let Some(existing) = found {
                return existing;
            }
            found = Some(func);
        }
    }
    found.unwrap_or_else(|| panic!("missing function {name}"))
}

fn first_arrow(program: &Program) -> &FunctionAst {
    program
        .arena
        .functions
        .iter()
        .find(|func| func.is_arrow)
        .expect("arrow")
}

#[test]
fn function_refs_include_outer_and_inner_names() {
    let source = "function outer(a){ let b=1; function inner(){ return a+b+x } return inner }";
    let (program, atoms) = parse_program(source, false).expect("parse");
    let outer = by_name(&program, &atoms, "outer");
    let inner = by_name(&program, &atoms, "inner");
    for name in ["a", "b", "x"] {
        assert!(refs(&program, inner, &atoms).contains(&name.to_owned()));
    }
    assert_eq!(refs(&program, outer, &atoms), ["x"]);
    assert!(outer.lazy.has(LazyBits::ALLOWED));
    assert!(inner.lazy.has(LazyBits::ALLOWED));
    assert!(!outer.lazy.has(LazyBits::DYNAMIC));
    assert!(!inner.lazy.has(LazyBits::DYNAMIC));
}

#[test]
fn method_arrow_records_super_and_this_and_method_is_allowed() {
    let source =
        "class B { get x() { return 1 } } class C extends B { m() { return () => super.x } }";
    let (program, atoms) = parse_program(source, false).expect("parse");
    let arrow = first_arrow(&program);
    assert!(arrow.lazy.has(LazyBits::ALLOWED));
    assert!(arrow.lazy.has(LazyBits::ALLOW_SUPER));
    assert!(arrow.lazy.has(LazyBits::IN_FUNCTION));
    assert!(refs(&program, arrow, &atoms).contains(&"this".to_owned()));
    let method = program
        .arena
        .functions
        .iter()
        .find(|func| func.kind == crate::parser::ast::FunctionKind::Method)
        .expect("method");
    assert!(method.lazy.has(LazyBits::ALLOWED));
}

#[test]
fn skipped_nested_functions_keep_this_arguments_and_rest_refs() {
    let source = "(function (...v) { function skipped() { return v.length; } \
        var arrow = () => { return this.x + arguments.length + v.length + typeof new.target; }; \
        return [skipped, arrow]; })(1, 2);";
    let (full, full_atoms) = parse_program(source, false).expect("full");
    let mut atoms = AtomTable::new();
    let prep = parse_script_with_lazy(source, &mut atoms, false, false, 1).expect("preparse");
    let skipped_full = by_name(&full, &full_atoms, "skipped");
    let skipped_prep = by_name(&prep, &atoms, "skipped");
    assert!(skipped_prep.lazy.has(LazyBits::PREPARSED));
    assert_eq!(
        refs(&prep, skipped_prep, &atoms),
        refs(&full, skipped_full, &full_atoms)
    );
    let arrow_full = first_arrow(&full);
    let arrow_prep = first_arrow(&prep);
    assert!(arrow_prep.lazy.has(LazyBits::PREPARSED));
    let mut full_refs = refs(&full, arrow_full, &full_atoms);
    let mut prep_refs = refs(&prep, arrow_prep, &atoms);
    full_refs.sort();
    prep_refs.sort();
    assert_eq!(prep_refs, full_refs);
    for name in ["arguments", "new.target", "this", "v"] {
        assert!(prep_refs.contains(&name.to_owned()), "{name}");
    }
}

#[test]
fn lazy_parse_reserves_a_smaller_arena_than_eager_parse() {
    let mut source = String::new();
    for i in 0..3_000 {
        source.push_str(&format!(
            "function f{i}(a) {{ var x = a + {i}; return x * 2; }}\n"
        ));
    }
    assert!(source.len() >= 128 * 1024);
    let (full, _) = parse_program(&source, false).expect("full");
    let mut atoms = AtomTable::new();
    let lazy = parse_script_with_lazy(&source, &mut atoms, false, false, 1).expect("lazy");
    assert!(lazy.arena.functions[0].lazy.has(LazyBits::PREPARSED));
    assert!(lazy.arena.exprs.capacity() * 2 <= full.arena.exprs.capacity());
}

#[test]
fn wide_scopes_bind_declared_names_after_sorting() {
    let mut source = String::from("function f() { ");
    for i in 0..24 {
        source.push_str(&format!("let n{i} = {i}; "));
    }
    source.push_str("return n0 + n17 + missing; }");
    let (program, atoms) = parse_program(&source, false).expect("parse");
    let func = by_name(&program, &atoms, "f");
    assert_eq!(refs(&program, func, &atoms), ["missing"]);
}

#[test]
fn immediate_callees_are_marked() {
    for source in [
        "(function(){})();",
        "!function(){}();",
        "new (function(){})()",
        "(function(){}).call(null)",
        "(function(){}.call(null))",
        "(function(){}).apply(null, [])",
        "(function(){}).bind(null)()",
        "(0, function(){})()",
        "(0, function(){}).call(null)",
        "(() => 1).call(null)",
        "new (0, function(){})()",
        "(function(){}.call(null));",
    ] {
        let (program, _atoms) = parse_program(source, false).expect("parse");
        let func = program
            .arena
            .functions
            .iter()
            .find(|func| !func.is_arrow)
            .unwrap_or_else(|| program.arena.functions.first().expect("function"));
        assert!(func.lazy.has(LazyBits::IMMEDIATE), "source {source}");
    }
    for source in [
        "var f = function(){}",
        "(function(){}).toString()",
        "(function(){}).bind(null)",
        "(function(){}).call",
    ] {
        let (program, _) = parse_program(source, false).expect("parse");
        let func = program.arena.functions.first().expect("function");
        assert!(!func.lazy.has(LazyBits::IMMEDIATE), "source {source}");
    }
}

#[test]
fn immediate_wrapper_marks_factory_arguments_only_for_literal_callees() {
    for source in [
        "(function(r, f){ return f() }).call(this, this, function(){ return 1 })",
        "(function(r, f){ return f() }).bind(this, this, function(){ return 1 })()",
    ] {
        let (program, _atoms) = parse_program(source, false).expect("parse");
        assert_eq!(program.arena.functions.len(), 2, "source {source}");
        for func in &program.arena.functions {
            assert!(func.lazy.has(LazyBits::IMMEDIATE), "source {source}");
        }
    }
    let (program, _atoms) =
        parse_program("foo.bind(this)(function(){ return 1 })", false).expect("parse");
    let func = program.arena.functions.first().expect("function");
    assert!(!func.lazy.has(LazyBits::IMMEDIATE));
}

#[test]
fn member_and_sequence_callees_are_marked_immediate() {
    for source in [
        "(function(){}).call(null);",
        "(function(){}).apply(null, []);",
        "(function(){}).bind(null)();",
        "(0, function(){})();",
        "(function(){}.apply(null, []));",
        "(function(){}.bind(null)());",
    ] {
        let (program, _atoms) = parse_program(source, false).expect("parse");
        let func = program
            .arena
            .functions
            .iter()
            .find(|func| !func.is_arrow)
            .expect("function");
        assert!(func.lazy.has(LazyBits::ALLOWED), "source {source}");
        assert!(func.lazy.has(LazyBits::IMMEDIATE), "source {source}");
    }
    for source in [
        "var f = function(){};",
        "function f(){}; f();",
        "(function(){}).callback();",
        "foo(function(){});",
    ] {
        let (program, _atoms) = parse_program(source, false).expect("parse");
        let func = program
            .arena
            .functions
            .iter()
            .find(|func| !func.is_arrow)
            .expect("function");
        assert!(func.lazy.has(LazyBits::ALLOWED), "source {source}");
        assert!(!func.lazy.has(LazyBits::IMMEDIATE), "source {source}");
    }
}

#[test]
fn dynamic_subtrees_mark_enclosing_functions() {
    for source in [
        "function f(){ eval('1') }",
        "function f(o){ with(o){} }",
        "function f(){ class C{ #x; m(){ return this.#x } } }",
        "function outer(){ return () => eval('1') }",
        "function outer(){ return function () { with ({}) {} } }",
    ] {
        let (program, atoms) = parse_program(source, false).expect("parse");
        let outer = program
            .arena
            .functions
            .iter()
            .find(|func| func.name.is_some())
            .expect("named function");
        assert!(outer.lazy.has(LazyBits::DYNAMIC), "source {source}");
        let _ = atoms;
    }
}

#[test]
fn context_flags_module_strict_and_in_function() {
    let source = "function f(){ \"use strict\"; return () => 1 }";
    let (program, _atoms) = parse_program(source, false).expect("parse");
    let func = by_name(&program, &_atoms, "f");
    assert!(func.strict);
    let arrow = first_arrow(&program);
    assert!(arrow.lazy.has(LazyBits::IN_FUNCTION));

    let mut atoms = AtomTable::new();
    let module = crate::parser::parse_module("const f = () => 1;", &mut atoms).expect("module");
    let arrow = first_arrow(&module);
    assert!(arrow.lazy.has(LazyBits::IS_MODULE));
}

#[test]
fn property_keys_are_not_references_but_property_bases_are() {
    let source = "function f(){ let o = { x(){}, y: x }; return base.prop }";
    let (program, atoms) = parse_program(source, false).expect("parse");
    let func = by_name(&program, &atoms, "f");
    assert_eq!(refs(&program, func, &atoms), ["x", "base"]);
    let method = program
        .arena
        .functions
        .iter()
        .find(|func| func.kind == crate::parser::ast::FunctionKind::Method)
        .expect("method");
    assert!(refs(&program, method, &atoms).is_empty());
}

#[test]
fn free_refs_deduplicate_within_one_function() {
    let mut source = String::from("function f(){ ");
    for _ in 0..100_000 {
        source.push_str("x; ");
    }
    source.push('}');
    let (program, atoms) = parse_program(&source, false).expect("parse");
    let func = by_name(&program, &atoms, "f");
    assert_eq!(func.free_refs.len, 1);
    assert_eq!(refs(&program, func, &atoms), vec!["x".to_owned()]);
}

#[test]
fn nested_functions_keep_reference_memory_linear() {
    // The shared nesting budget rejects deeper input; 200 levels exercise propagation.
    const NESTED: usize = 200;
    let mut source = String::from("function f0(){ let x = 1; ");
    for i in 1..NESTED {
        source.push_str(&format!("function f{i}(){{ x; "));
    }
    for _ in 0..NESTED {
        source.push('}');
    }
    let (program, atoms) = parse_program(&source, false).expect("parse");
    let total: usize = program
        .arena
        .functions
        .iter()
        .map(|func| func.free_refs.len as usize)
        .sum();
    assert_eq!(total, NESTED - 1);
    for func in &program.arena.functions {
        let Some(atom) = func.name else { continue };
        let Some(name) = atoms.resolve(atom) else {
            continue;
        };
        if name == "f0" {
            assert_eq!(func.free_refs.len, 0);
        } else if name.starts_with('f') {
            assert_eq!(func.free_refs.len, 1);
        }
    }
}

#[test]
fn a_failed_arrow_does_not_lose_references() {
    let source = "function outer(x, y) {
        var z; return ((a = x, b = function () { return x + y }, /**/ c.d), () => z, function () { x })
    }";
    let (program, atoms) = parse_program(source, false).expect("parse");
    let outer = by_name(&program, &atoms, "outer");
    let mut names = refs(&program, outer, &atoms);
    names.sort();
    assert_eq!(names, ["a", "b", "c"]);
    let inner = program
        .arena
        .functions
        .iter()
        .filter(|func| func.name.is_none());
    let inner: Vec<_> = inner.map(|func| refs(&program, func, &atoms)).collect();
    assert_eq!(inner, [vec!["x", "y"], vec!["z"], vec!["x"]]);
}

#[test]
fn param_defaults_do_not_see_body_bindings() {
    let source = "function f(a = x) { var x = 1; return a + x }";
    let (program, atoms) = parse_program(source, false).expect("parse");
    let func = by_name(&program, &atoms, "f");
    assert_eq!(refs(&program, func, &atoms), ["x"]);
}

#[test]
fn class_field_and_static_block_scopes_bind_this_and_reject_arguments() {
    let source = "const f = () => class C { x = this; static { this } }";
    let (program, atoms) = parse_program(source, false).expect("parse");
    let arrow = first_arrow(&program);
    assert!(refs(&program, arrow, &atoms).is_empty());

    let field_arrow = "const g = () => class C { x = () => this }";
    let (program, atoms) = parse_program(field_arrow, false).expect("parse");
    let arrow = first_arrow(&program);
    assert_eq!(refs(&program, arrow, &atoms), ["this"]);

    assert!(parse_program("function f(){ class C { x = arguments } }", false).is_err());
    assert!(parse_program("function f(){ class C { static { arguments } } }", false).is_err());
}

#[test]
fn switch_catch_and_for_let_scopes_bind_their_names() {
    let source = "function f(){ switch (d) { case x + y: let x; break; } \
                  try {} catch (e) { e; g } for (let i = j; i < k; i++) { i; l } \
                  for (let p of list) { p; q } }";
    let (program, atoms) = parse_program(source, false).expect("parse");
    let func = by_name(&program, &atoms, "f");
    assert_eq!(
        refs(&program, func, &atoms),
        ["d", "y", "g", "j", "k", "l", "list", "q"]
    );
}

#[test]
fn annex_b_block_functions_bind_only_in_sloppy_functions() {
    let source = "function sloppy(){ { function g(){} } return g } \
                  function strict(){ 'use strict'; { function g(){} } return g }";
    let (program, atoms) = parse_program(source, false).expect("parse");
    assert!(refs(&program, by_name(&program, &atoms, "sloppy"), &atoms).is_empty());
    assert_eq!(
        refs(&program, by_name(&program, &atoms, "strict"), &atoms),
        ["g"]
    );
}
