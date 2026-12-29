// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class, module, template, and regexp syntax tests.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::super::ast::{ExprKind, ModuleItem, StmtKind};
use super::super::*;
use super::{parse_err, parse_module_err, parse_module_ok, parse_ok, parse_program};

#[test]
fn large_module_name_lists_detect_duplicates() {
    let names: Vec<String> = (0..40).map(|i| format!("m{i}")).collect();
    let unique = names.join(", ");
    parse_module_ok(&format!("import {{{unique}}} from \"m\";"));
    let mut duplicate = names.clone();
    duplicate.push("m0".into());
    let duplicate = duplicate.join(", ");
    parse_module_err(&format!("import {{{duplicate}}} from \"m\";"));
    let declarations = names
        .iter()
        .map(|name| format!("let {name};"))
        .collect::<Vec<_>>()
        .join(" ");
    parse_module_ok(&format!("{declarations} export {{{unique}}};"));
    parse_module_err(&format!("{declarations} export {{{duplicate}}};"));
    let attrs = (0..40)
        .map(|i| format!("a{i}: \"v\""))
        .collect::<Vec<_>>()
        .join(", ");
    parse_module_ok(&format!("import x from \"m\" with {{{attrs}}};"));
    parse_module_err(&format!("import x from \"m\" with {{{attrs}, a0: \"w\"}};"));
}

#[test]
fn classes_private_fields_and_static_blocks() {
    for source in [
        "class A { #x; constructor(x) { this.#x = x; } get x() { return this.#x; } set x(v) { this.#x = v; } }",
        "class A { static created = 0; static { A.created++; } }",
        "class B extends A { constructor() { super(); } m() { return super.m(); } }",
        "class C { #x() {} static #y() {} get #z() { return 1; } set #z(v) {} }",
        "class D { static constructor() {} }",
        "class E { accessor x = 1; static accessor y; accessor = 2; static = 3; }",
        "class F { [expr]() {} [expr] = 1; async *m() { yield 1; } #p = 1; }",
        "class G extends mixin(Base) { constructor() { const f = () => super(); f(); } }",
        "({ m() { return super.x; }, async *g() { yield 1; } });",
        "class H { static { super.x; } }",
        "class I { #x; m(o) { return #x in o; } }",
        "async function* g() { for await (const x of y) { yield x; } }",
        "async function f() { for await (const x of y) {} }",
        "function* g() { const x = yield a ? b : c; }",
        "new Foo(); new Foo; new Foo.bar; new new Foo()();",
    ] {
        parse_ok(source);
    }
    for source in [
        "class A { #x; #x; }",
        "class A { constructor() {} constructor() {} }",
        "class A { static prototype() {} }",
        "class A { constructor = 1; }",
        "class A { static constructor = 1; }",
        "class A { get x(a) {} }",
        "class A { set x() {} }",
        "class A { set x(a, b) {} }",
        "class A { set x(...a) {} }",
        "class A { constructor() { super(); } }",
        "class A { m() { return this.#y; } }",
        "class A { static { return; } }",
        "class A { static { await; } }",
        "class A { m() { return #x in this; } }",
    ] {
        parse_err(source);
    }
    let (program, _) = parse_program(
        "class A extends B { #x = 1; constructor() { super(); } }",
        false,
    )
    .expect("class");
    let stmt = program.statements()[0];
    match &program.arena.stmt(stmt).kind {
        StmtKind::ClassDecl { class } => {
            let node = &program.arena.classes[class.0 as usize];
            assert_eq!(program.arena.class_elems(node.elems).len(), 2);
        }
        _ => panic!("expected class decl"),
    }
}

#[test]
fn class_field_initializer_context() {
    for source in [
        "async function f() { return class { x = await; }; }",
        "var await = 1; class C { x = await };",
        "class C { x = await };",
    ] {
        parse_ok(source);
    }
    for source in [
        "async () => class { [await] = 1 };",
        "async () => class { x = await 1 };",
        "class C { x = await 1 };",
    ] {
        parse_err(source);
    }
    parse_module_err("class C { x = await };");
}

#[test]
fn esm_imports_exports_and_attributes() {
    for source in [
        "import \"side.js\";",
        "import def from \"m.js\";",
        "import def, { a, b as c, default as d } from \"m.js\";",
        "import * as ns from \"m.js\";",
        "import def, * as ns from \"m.js\";",
        "import {} from \"m.js\";",
        "import { a, } from \"m.js\";",
        "import { \"str-name\" as x } from \"m.js\";",
        "import data from \"./data.json\" with { type: \"json\" };",
        "import \"./x.js\" with { \"type\": \"js\" };",
        "export const x = 1;",
        "export let y = 2, z = 3;",
        "export var a = 1;",
        "export function f() {}",
        "export async function g() {}",
        "export class C {}",
        "export default 1 + 2;",
        "export default function () {}",
        "export default function named() {}",
        "export default async function* gen() {}",
        "export default class {}",
        "export default class Named {}",
        "export { x };",
        "export { x as y, z as default };",
        "export { x } from \"m.js\";",
        "export { default } from \"m.js\";",
        "export { \"a-b\" as c } from \"m.js\";",
        "export * from \"m.js\";",
        "export * as ns from \"m.js\";",
        "export * from \"./data.json\" with { type: \"json\" };",
        "await topLevel();",
        "const x = import(\"m.js\");",
        "const m = import.meta.url;",
        "const p = import(\"m.js\", { with: { type: \"json\" } });",
    ] {
        parse_module_ok(source);
    }
    for source in [
        "import { default } from \"m.js\";",
        "import { a, a } from \"m.js\";",
        "import x from \"a.js\"; import { x } from \"b.js\";",
        "import let from \"m.js\";",
        "import x from \"m.js\"\nlet x = 1;",
        "import x from \"m.js\"; var x;",
        "export { a as b, c as b };",
        "export { \"a\" };",
        "import { a } from \"m.js\" with { type: 1 };",
        "import { a } from \"m.js\" with { type: \"a\", type: \"b\" };",
        "{ import x from \"m.js\"; }",
        "function f() { export const x = 1; }",
    ] {
        parse_module_err(source);
    }
    parse_module_ok("await 1; export const x = 2; function* g() { yield 1; }");
    parse_ok("const p = import(\"m.js\");");
    parse_ok("import(\"m.js\").then(f);");
    parse_err("import.meta;");
    parse_err("export const x = 1;");
    parse_err("import x from \"m.js\";");
    parse_err("await 1;");
    parse_module_ok("function f() { const g = async () => await 1; }");
    parse_module_err("function f() { const g = () => await; }");
    let mut atoms = crate::atom::AtomTable::new();
    let program =
        parse_module("import a from \"a.js\"; export default a;", &mut atoms).expect("module");
    let items = program.module_items();
    assert_eq!(items.len(), 2);
    let first = &program.arena.module_items[items[0].0 as usize];
    assert!(matches!(first, ModuleItem::Import(_)));
    let second = &program.arena.module_items[items[1].0 as usize];
    assert!(matches!(second, ModuleItem::Export(_)));
}

#[test]
fn module_html_like_comments_only_error_at_real_comments() {
    for source in [
        "var r = /<!--/;",
        "var r = /[<!--]/;",
        "var r = /-->/;",
        "let x = 1, y = 2; x-->y;",
        "let s = `<!-- -->`;",
        "let s = `${`<!--`}`;",
        "let s = `${/<!--/}`;",
        "let s = \"<!-- -->\";",
        "let s = '<!-- -->';",
        "// <!-- -->\nlet a = 1;",
        "/* <!-- --> */\nlet a = 1;",
        "let f = (x) => x;\nf`<!--`;",
        "var r = /[/]<!--/;",
        "var x = 1; x --> y;",
    ] {
        parse_module_ok(source);
    }
    for source in [
        "--> hidden",
        "let a = 1;\n--> hidden",
        "let a = 1;\n  \t--> hidden",
        "/*a*/--> hidden",
        "/*a\n*/--> hidden",
        "let a = 1; <!-- hidden",
        "let a = 1;<!-- hidden",
        "let x = 1; --> y",
        "let x = 1; x = 1 /*a*/ --> y;",
    ] {
        parse_module_err(source);
    }
}

#[test]
fn template_and_regexp_and_bigint_combinations() {
    parse_ok("const s = `a${b}c${`nested${d}`}e`;");
    parse_ok("tag`a${b}c`;");
    parse_ok("tag`invalid \\u{zz} cooked`;");
    parse_err("`invalid \\u{zz} cooked`;");
    parse_ok("for (const x of /a/g[Symbol.matchAll](\"aaa\")) {}");
    parse_ok("const n = 9007199254740993n ** 2n;");
    parse_ok("const m = { [`k${1}`]: /x/i };");
    parse_ok("const arr = [1, , 3, ...rest,];");
    parse_ok("f(1, ...args,);");
    parse_ok("new F(...args,);");
    let (program, _) = parse_program("a = b => b", false).expect("parse");
    let stmt = program.statements()[0];
    match &program.arena.stmt(stmt).kind {
        StmtKind::Expr { expr } => match &program.arena.expr(*expr).kind {
            ExprKind::Assign { value, .. } => {
                assert!(matches!(
                    program.arena.expr(*value).kind,
                    ExprKind::Arrow(_)
                ));
            }
            _ => panic!("expected assign"),
        },
        _ => panic!("expected expr stmt"),
    }
}
