// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inferred function and class names from object literals and initializers.

use crate::DefaultHost;
use crate::realm::Realm;
use crate::value::Value;

fn run_with(source: &str, single: bool) -> Option<String> {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let id = if single {
        match crate::compiler::single_pass::try_compile_script_single_pass(
            source,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
        ) {
            None => return None,
            Some(Ok(id)) => id,
            Some(Err(error)) => panic!("{source}: {error}"),
        }
    } else {
        let program = crate::parser::parse_script(source, &mut vm.atoms, false)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        crate::compiler::compile_script(
            &program,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            false,
        )
        .unwrap_or_else(|error| panic!("{source}: {error}"))
    };
    for index in 1..=vm.chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        if let Some(body) = vm
            .chunks
            .get(crate::value::ChunkId::new(raw))
            .and_then(|chunk| chunk.as_resident())
        {
            crate::compiler::verify_chunk(body).unwrap_or_else(|error| panic!("{source}: {error}"));
        }
    }
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let mut host = DefaultHost;
    let value = vm
        .execute_chunk(id, this, &[], &mut host)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let text = crate::vm::ops::to_string_value_with_host(vm, &mut host, value)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let Some(id) = text.as_string() else {
        panic!("{source}: result is not a string");
    };
    Some(vm.heap.strings.to_rust_string_lossy(id))
}

fn eval(source: &str) -> String {
    let ast = run_with(source, false).expect("ast result");
    if let Some(single) = run_with(source, true) {
        assert_eq!(single, ast, "single-pass vs AST mismatch for {source}");
    }
    ast
}

#[test]
fn object_literal_member_names() {
    let cases: &[(&str, &str)] = &[
        ("({ id: function(){} }).id.name", "id"),
        ("({ id: () => {} }).id.name", "id"),
        ("({ id: class {} }).id.name", "id"),
        ("({ id: function*(){} }).id.name", "id"),
        (
            r#"Object.getOwnPropertyDescriptor({ get id(){} }, "id").get.name"#,
            "get id",
        ),
        (
            r#"var o = { set id(v){} }; Object.getOwnPropertyDescriptor(o, "id").set.name"#,
            "set id",
        ),
        (
            r#"Object.getOwnPropertyDescriptor({get b(){}},"b").get.name"#,
            "get b",
        ),
        (
            r#"Object.getOwnPropertyDescriptor({set b(v){}},"b").set.name"#,
            "set b",
        ),
        ("({ id(){} }).id.name", "id"),
        ("({m(){}}).m.name", "m"),
        (r#"var k = "x"; ({ [k]: function(){} }).x.name"#, "x"),
        (
            r#"var m = Symbol("method"); ({ [m](){} })[m].name"#,
            "[method]",
        ),
        ("var s = Symbol(); ({ [s]: function(){} })[s].name", ""),
        (
            r#"var s = Symbol("test262"); ({ get [s](){} }); Object.getOwnPropertyDescriptor(({ get [s](){} }), s).get.name"#,
            "get [test262]",
        ),
        (
            "({ [Symbol.iterator]: function(){} })[Symbol.iterator].name",
            "[Symbol.iterator]",
        ),
        (
            "({[Symbol.iterator](){}})[Symbol.iterator].name",
            "[Symbol.iterator]",
        ),
        (r#"({ "a b": function(){} })["a b"].name"#, "a b"),
        ("({ 123: function(){} })[123].name", "123"),
        ("({ x: function x(){} }).x.name", "x"),
        ("var f = function(){}; ({ p: f }).p.name", "f"),
        (r#"({ "*": function*(){} })["*"].name"#, "*"),
        (
            r#"var d = Object.defineProperty({}, "x", {value: function(){}}); Object.getOwnPropertyDescriptor(d, "x").value.name"#,
            "value",
        ),
        ("({set: function(){}}).set.name", "set"),
        ("var o = { m() { return this === o } }; o.m()", "true"),
        (
            "class B { m() { return 1 } }; class C extends B { m() { return super.m() + 1 } }; new C().m()",
            "2",
        ),
        (
            "(function(){ var n; var C = class { static f = (n = this.name) }; return n })()",
            "C",
        ),
        (
            "function C(arg){ this.length = 0 }; [1,2].map(function(){}).length",
            "2",
        ),
        (
            "var n; (function(){ return class { static f = (n = this.name) } })(); n",
            "",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
