// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Skipped inner functions keep the rest list and the arguments object of the function around them.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const CASES: [(&str, &str); 13] = [
    (
        "(function (...v) { function next() { @ return v.length + ':' + v[1]; } show(next()); })(1, 2, 3);",
        "3:2",
    ),
    (
        "(function (...v) { function add() { @ v.push(9); return pad.length; } add(); show(v.length + ':' + v.join()); })(1, 2, 3);",
        "4:1,2,3,9",
    ),
    (
        "(function (...v) { later = () => { @ return v[1] + ':' + v.length; }; return v[0]; })(1, 2, 3); show(later());",
        "2:3",
    ),
    (
        "(function (...v) { class A { m() { @ return v.length; } get g() { @ return v[2]; } static s() { @ return v.join(); } } show(new A().m() + ':' + new A().g + ':' + A.s()); })(1, 2, 3);",
        "3:3:1,2,3",
    ),
    (
        "(function (...v) { var o = { m() { @ return v.length; }, ['k' + 1]() { @ return v[2]; }, get g() { @ return v[0]; } }; show(o.m() + ':' + o.k1() + ':' + o.g); })(1, 2, 3);",
        "3:3:1",
    ),
    (
        "(function (...v) { function deep() { @ return function () { @ return () => { @ return v.join('-'); }; }; } show(deep()()()); })(1, 2, 3);",
        "1-2-3",
    ),
    (
        "!function (...v) { function* all() { @ for (var i = 0; i < v.length; i++) yield v[i]; } show([...all()].join()); }(1, 2, 3);",
        "1,2,3",
    ),
    (
        "(function () { var f = () => { @ return arguments.length + ':' + arguments[1]; }; show(f()); })(4, 5, 6);",
        "3:5",
    ),
    (
        "(function () { later = () => { @ return arguments.length + ':' + arguments[1]; }; })(4, 5, 6); show(later());",
        "3:5",
    ),
    (
        "(function (a, b) { function set() { @ a = 42; return pad.length; } set(); show(arguments[0] + ':' + arguments.length); })(4, 5, 6);",
        "42:3",
    ),
    (
        "(function (a, b) { function get() { @ return a; } arguments[0] = 77; show(get() + ':' + a); })(4, 5, 6);",
        "77:77",
    ),
    (
        "(function (a, b) { var args = arguments; function set() { @ a = 43; return pad.length; } later = () => { set(); return args[0]; }; })(4, 5, 6); show(later());",
        "43",
    ),
    (
        "(function (...v) { later = { m() { @ return v.length; } }; })(1, 2, 3); show(later.m());",
        "3",
    ),
];

/// One script that is large enough for the preparser, with every case behind a catch of its own.
/// The expected values come from Chrome, and scripts below that size never showed the fault.
fn large_script() -> String {
    let body = format!("var pad = '{}';", "x".repeat(330));
    let mut script = " ".repeat(crate::parser::preparse::MIN_PREPARSE_SOURCE);
    script.push_str("var out = [], later; function show(text) { out.push(text); }\n");
    for (case, _) in CASES {
        let case = case.replace('@', &body);
        script.push_str(&format!("try {{ {case} }} catch (e) {{ show(e.name); }}\n"));
    }
    script.push_str("out.join('|')");
    script
}

fn expected() -> String {
    CASES.map(|(_, text)| text).join("|")
}

#[test]
fn skipped_functions_keep_the_rest_list_and_arguments_in_large_scripts() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    let script = large_script();
    assert_eq!(engine.eval_script(&script).expect("script"), expected());
    let wrapped = format!("(0, eval)({script:?})");
    assert_eq!(engine.eval_script(&wrapped).expect("eval"), expected());
}

#[test]
fn skipped_functions_keep_the_rest_list_and_arguments_when_compiled_late() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        engine.eval_script(&large_script()).expect("script"),
        expected()
    );
}

fn indirect_eval_tdz_source(large: bool) -> String {
    let prefix = if large {
        " ".repeat(crate::parser::preparse::MIN_PREPARSE_INDIRECT_EVAL_SOURCE)
    } else {
        String::new()
    };
    let fill = if large {
        format!("var p = '{}'; ", "x".repeat(80))
    } else {
        String::new()
    };
    format!(
        "{prefix}\n\
         const out = [];\n\
         const run = (fn) => {{ try {{ out.push(String(fn())); }} catch (e) {{ out.push(e.name); }} }};\n\
         function readLet() {{ {fill}return x; }}\n\
         function writeLet() {{ {fill}x = 99; return x; }}\n\
         function readConst() {{ {fill}return c; }}\n\
         function writeConst() {{ {fill}c = 50; return c; }}\n\
         function makeClass() {{ {fill}return new C().v; }}\n\
         function chainA() {{ {fill}return chainB(); }}\n\
         function chainB() {{ {fill}return x; }}\n\
         function readFolded() {{ {fill}return K + 1; }}\n\
         run(readLet);\n\
         run(writeLet);\n\
         run(readConst);\n\
         run(makeClass);\n\
         run(chainA);\n\
         run(readFolded);\n\
         run(readHoisted);\n\
         let x = 1;\n\
         const c = 42;\n\
         class C {{ constructor() {{ this.v = 7; }} }}\n\
         const K = 10;\n\
         let h = 5;\n\
         function readHoisted() {{ {fill}return h; }}\n\
         run(readLet);\n\
         run(writeLet);\n\
         run(readConst);\n\
         run(writeConst);\n\
         run(makeClass);\n\
         run(chainA);\n\
         run(readFolded);\n\
         run(readHoisted);\n\
         let after = 123;\n\
         function readAfter() {{ {fill}return after; }}\n\
         run(readAfter);\n\
         out.join('|')"
    )
}

#[test]
fn indirect_eval_no_refs_functions_preserve_tdz_large_and_small() {
    let expected = concat!(
        "ReferenceError|ReferenceError|ReferenceError|ReferenceError|",
        "ReferenceError|ReferenceError|ReferenceError|",
        "1|99|42|TypeError|7|99|11|5|123"
    );
    let large = indirect_eval_tdz_source(true);
    let small = indirect_eval_tdz_source(false);

    // Confirm the large indirect eval actually preparses top-level functions with `NO_REFS`,
    // so this test exercises the exact `BodyScanner::visit_function` path.
    let mut atoms = crate::atom::AtomTable::new();
    let rules = crate::parser::EvalRules {
        preparse_min_bytes: 256,
        in_indirect_eval: true,
        ..Default::default()
    };
    let parsed = crate::parser::parse_script_rules(&large, &mut atoms, false, rules)
        .expect("parse large indirect eval");
    let no_refs_count = parsed
        .arena
        .functions
        .iter()
        .filter(|f| f.lazy.has(crate::parser::ast::LazyBits::NO_REFS))
        .count();
    assert!(
        no_refs_count >= 8,
        "expected NO_REFS functions, got {no_refs_count}"
    );

    for source in [&large, &small] {
        let wrapped = format!("(0, eval)({source:?})");
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation(256);
        assert_eq!(engine.eval_script(&wrapped).expect("lazy 256"), expected);
        let mut forced = crate::Engine::new().expect("forced");
        forced.realm_mut().vm.enable_lazy_compilation_forced();
        assert_eq!(forced.eval_script(&wrapped).expect("forced"), expected);
    }

    // A lexical declared before any `NO_REFS` function still avoids TDZ checks when only
    // read after initialization, keeping post-init bindings free of unnecessary checks.
    let after_only = format!(
        "{}\nlet before = 123;\nfunction readBefore() {{ var p = '{}'; return before; }}\nreadBefore();",
        " ".repeat(crate::parser::preparse::MIN_PREPARSE_INDIRECT_EVAL_SOURCE),
        "x".repeat(80),
    );
    let mut atoms2 = crate::atom::AtomTable::new();
    let eval_atom = atoms2.intern("eval");
    let before_atom = atoms2.intern("before");
    let rules2 = crate::parser::EvalRules {
        preparse_min_bytes: 256,
        in_indirect_eval: true,
        ..Default::default()
    };
    let prog = crate::parser::parse_script_rules(&after_only, &mut atoms2, false, rules2)
        .expect("parse after_only");
    let mut decls = crate::compiler::scope::collect_block_lexicals(&prog.arena, prog.statements());
    crate::compiler::scope::analyze_lexicals(&prog.arena, prog.statements(), &mut decls, eval_atom);
    let before_decl = decls
        .iter()
        .find(|d| d.atom == before_atom)
        .expect("before decl");
    assert!(!before_decl.needs_tdz);
}

#[test]
fn early_reads_marks_unwritten_vars_for_no_refs_functions() {
    let prefix = " ".repeat(crate::parser::preparse::MIN_PREPARSE_SOURCE);
    let pad = "x".repeat(80);
    // An unhoisted function expression only reads vars not yet written (`b`, not `a`).
    // A hoisted declaration may run before `var a = 1`, so both `a` and `b` are marked.
    for (stmt, want) in [
        (
            format!("var f = function() {{ var p = '{pad}'; return b; }};"),
            0b10,
        ),
        (
            format!("function skip() {{ var p = '{pad}'; return b; }}"),
            0b11,
        ),
    ] {
        let source = format!("{prefix}\nvar a = 1;\n{stmt}\nvar b = 2;\n");
        let mut atoms = crate::atom::AtomTable::new();
        let a = atoms.intern("a");
        let b = atoms.intern("b");
        let prog = crate::parser::parse_script_with_lazy(&source, &mut atoms, false, false, 256)
            .expect("parse");
        assert!(
            prog.arena
                .functions
                .iter()
                .any(|f| f.lazy.has(crate::parser::ast::LazyBits::NO_REFS))
        );
        let mask = crate::compiler::scope::early_reads(&prog.arena, prog.statements(), &[a, b]);
        assert_eq!(mask & 0b11, want);
    }
}

#[test]
fn function_body_distinguishes_stmts_expr_and_preparsed() {
    let pad = " ".repeat(crate::parser::preparse::MIN_PREPARSE_SOURCE);
    let fill = "x".repeat(80);
    let src = format!(
        "{pad}\n\
         const a = () => 1;\n\
         function small() {{ return 2; }}\n\
         function skipped() {{ var p = '{fill}'; return y; }}\n"
    );
    let mut atoms = crate::atom::AtomTable::new();
    let prog =
        crate::parser::parse_script_with_lazy(&src, &mut atoms, false, false, 256).expect("parse");
    let mut saw_expr = false;
    let mut saw_stmts = false;
    let mut saw_preparsed = false;
    for func in &prog.arena.functions {
        match func.body(&prog.arena) {
            crate::parser::ast::FunctionBody::Expr(_) => saw_expr = true,
            crate::parser::ast::FunctionBody::Stmts { stmts, .. } if !stmts.is_empty() => {
                saw_stmts = true;
            }
            crate::parser::ast::FunctionBody::Preparsed { no_refs, .. } if no_refs => {
                saw_preparsed = true;
            }
            _ => {}
        }
    }
    assert!(saw_expr && saw_stmts && saw_preparsed);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "walk_function called on a preparsed function")]
fn walk_function_rejects_preparsed_functions_in_debug_builds() {
    struct NoopVisitor;
    impl crate::parser::ast::visit::AstVisitor for NoopVisitor {}

    let src = format!(
        "{}\nfunction skipped() {{ var p = '{}'; return 1; }}\n",
        " ".repeat(crate::parser::preparse::MIN_PREPARSE_SOURCE),
        "x".repeat(80),
    );
    let mut atoms = crate::atom::AtomTable::new();
    let prog =
        crate::parser::parse_script_with_lazy(&src, &mut atoms, false, false, 256).expect("parse");
    let skipped = prog
        .arena
        .functions
        .iter()
        .position(|f| f.lazy.has(crate::parser::ast::LazyBits::PREPARSED))
        .expect("preparsed function");
    let mut visitor = NoopVisitor;
    crate::parser::ast::visit::walk_function(
        &mut visitor,
        &prog.arena,
        crate::parser::ast::FnId(skipped as u32),
    );
}

#[test]
fn preparsed_class_constructors_in_large_script_match_chrome() {
    let prefix = " ".repeat(crate::parser::preparse::MIN_PREPARSE_SOURCE);
    let pad = format!("/* {} */", "p".repeat(64));
    let script = format!(
        "{prefix}\n\
         var out = [];\n\
         (function (...v) {{\n\
             class RestCapture {{ constructor() {{ {pad} out.push(v.join()); }} }}\n\
             new RestCapture();\n\
         }})('R', 1, 214);\n\
         (function (a) {{\n\
             class ArgWrite {{ constructor() {{ {pad} a = 42; }} }}\n\
             new ArgWrite();\n\
             out.push(arguments[0] + ',' + a);\n\
         }})(4);\n\
         class Base {{\n\
             bField = 10;\n\
             #bp = 5;\n\
             constructor(a, b = 1, ...rest) {{\n\
                 {pad}\n\
                 this.baseVal = a + this.bField + this.#bp;\n\
                 this.nt = new.target.name;\n\
                 this.extra = b + rest.length;\n\
             }}\n\
             tag() {{ return 'base'; }}\n\
         }}\n\
         class Sub extends Base {{\n\
             sField = this.baseVal + 1;\n\
             #sp = 7;\n\
             constructor(a, ...rest) {{\n\
                 {pad}\n\
                 super(a, ...rest);\n\
                 this.tagVal = super.tag();\n\
                 this.privSum = this.sField + this.#sp;\n\
                 this.pmVal = this.#pm();\n\
             }}\n\
             #pm() {{ return this.sField + 1; }}\n\
             tag() {{ return 'sub'; }}\n\
         }}\n\
         class SubNoPrivInCtor extends Base {{\n\
             sField = 100;\n\
             #sp = 8;\n\
             constructor(a) {{\n\
                 {pad}\n\
                 super(a);\n\
                 this.tagVal = super.tag();\n\
             }}\n\
             readP() {{ return this.#sp; }}\n\
         }}\n\
         const metaBefore = [Base.name, Base.length, Sub.name, Sub.length,\n\
             Object.getPrototypeOf(Sub) === Base,\n\
             Sub.prototype.constructor === Sub].join('|');\n\
         out.push(metaBefore);\n\
         out.join(' :: ')"
    );
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    let first = engine.eval_script(&script).expect("setup");
    assert_eq!(first, "R,1,214 :: 42,42 :: Base|1|Sub|1|true|true");
    let class = engine
        .eval_value("SubNoPrivInCtor")
        .expect("class")
        .as_object()
        .expect("class object");
    let vm = &engine.realm().vm;
    let chunk_id = crate::vm::upvalue::closure_chunk_of_id(vm, class).expect("ctor chunk");
    assert!(matches!(
        vm.chunks.get(chunk_id).expect("chunk").storage,
        crate::compiler::bytecode::ChunkStorage::Lazy(_)
    ));
    let second = engine
        .eval_script(
            "(() => {\n\
             const s = new Sub(4, 5, 6);\n\
             const n = new SubNoPrivInCtor(4);\n\
             return [\n\
                 s.baseVal, s.nt, s.sField, s.tagVal, s.privSum, s.pmVal,\n\
                 n.nt, n.tagVal, n.sField, n.readP(),\n\
                 Object.getPrototypeOf(n) === SubNoPrivInCtor.prototype,\n\
             ].join(',');\n\
             })()",
        )
        .expect("constructors");
    let vm = &engine.realm().vm;
    assert!(matches!(
        vm.chunks.get(chunk_id).expect("chunk").storage,
        crate::compiler::bytecode::ChunkStorage::Resident(_)
    ));
    assert_eq!(
        format!("{first} :: {second}"),
        concat!(
            "R,1,214 :: 42,42 :: Base|1|Sub|1|true|true :: ",
            "19,Sub,20,base,27,21,SubNoPrivInCtor,base,100,8,true"
        )
    );
    let tdz = format!(
        "{prefix}\n\
         class Tdz {{ constructor() {{ {pad} return x; }} }}\n\
         let seen = 'none';\n\
         try {{ new Tdz(); }} catch (e) {{ seen = e.name; }}\n\
         let x = 1;\n\
         seen"
    );
    let mut tdz_engine = crate::Engine::new().expect("tdz engine");
    tdz_engine.realm_mut().vm.enable_lazy_compilation(256);
    assert_eq!(tdz_engine.eval_script(&tdz).expect("tdz"), "ReferenceError");
    let syntax = format!(
        "{prefix}\n\
         class Base {{ constructor() {{ {pad} super(); }} }}\n\
         0"
    );
    let mut syntax_engine = crate::Engine::new().expect("syntax engine");
    syntax_engine.realm_mut().vm.enable_lazy_compilation(256);
    let error = syntax_engine
        .eval_script(&syntax)
        .expect_err("constructor super in base class");
    assert_eq!(error.kind, crate::error::ErrorKind::SyntaxError);
}

#[test]
fn preparsed_async_and_generators_in_large_script_match_chrome() {
    let prefix = " ".repeat(crate::parser::preparse::MIN_PREPARSE_SOURCE);
    let pad = format!("/* {} */", "p".repeat(64));
    let script = format!(
        "{prefix}\n{}",
        r#"
var out = [];
function newErr(fn) { try { new fn(); return 'no'; } catch (e) { return e.name; } }
function methodOk(fn, ctor, name, len, protoType) {
    return fn instanceof ctor && typeof fn.prototype === protoType &&
        fn.length === len && fn.name === name && newErr(fn) === 'TypeError';
}
(function (...v) {
    function* g1() {
        @PAD@ yield 'G1:' + v.length + ',' + v[1] + ':' + v[2] + ':' + v[3];
    }
    out.push(g1().next().value);
})(7, 7, 7, 7, 7, 7, 7);
class Base {
    tag() { return 'base'; }
    aTag() { return 'abase'; }
    gTag() { return 'gbase'; }
}
class Sub extends Base {
    async am(x) {
        @PAD@ return await (super.aTag() + ':' + super.tag() + ':' + x + ':' + arguments[1]);
    }
    *gm(x, ...v) {
        @PAD@ yield super.gTag() + '+' + super.tag() + ':' + x + ':' + v[0];
    }
    async *agm(x) {
        @PAD@ yield await (super.tag() + ':' + x + ':' + arguments[1] + '+' +
            super.tag() + ':' + (x + 1) + ':' + arguments[2]);
    }
    static async sm(x) {
        @PAD@ return 'st:' + x;
    }
    static *sg(x) {
        @PAD@ yield 'sg:' + x;
    }
}
const sub = new Sub();
async function plainAsync(x) {
    @PAD@ return await x;
}
const plainArrow = async (...v) => {
    @PAD@ return await v[0] + '+' + v[1];
};
function* plainGen(x, ...v) {
    @PAD@ yield x; yield* v;
}
async function* plainAsyncGen(x) {
    @PAD@ yield await x + 1;
}
const AF = Object.getPrototypeOf(plainAsync).constructor;
const GF = Object.getPrototypeOf(plainGen).constructor;
const AGF = Object.getPrototypeOf(plainAsyncGen).constructor;
const meta = [
    plainAsync instanceof AF, typeof plainAsync.prototype === 'undefined',
    plainAsync.length, plainAsync.name, newErr(plainAsync),
    plainGen instanceof GF, typeof plainGen.prototype,
    plainGen.prototype instanceof Object, plainGen.length, plainGen.name, newErr(plainGen),
    plainAsyncGen instanceof AGF, typeof plainAsyncGen.prototype,
    plainAsyncGen.prototype instanceof Object, plainAsyncGen.length,
    plainAsyncGen.name, newErr(plainAsyncGen),
    methodOk(Sub.prototype.am, AF, 'am', 1, 'undefined'),
    methodOk(Sub.prototype.gm, GF, 'gm', 1, 'object'),
    methodOk(Sub.prototype.agm, AGF, 'agm', 1, 'object'),
];
out.push('M:' + meta.join(','));
(function (a) {
    const o = {
        async am(x, ...v) {
            @PAD@ return await (x + '+' + v[0]);
        },
        *gm(x, ...v) {
            @PAD@ a = x; yield 'R';
        },
        async *agm(x, ...v) {
            @PAD@ yield await (x + '+' + v[0]);
        },
    };
    globalThis.obj = o;
    const before = arguments[0];
    const r = o.gm(9, 3).next().value;
    out.push('A:' + r + ',' + a + ':' + before + '|' + arguments.length);
})(1, 2, 3, 4);
out.join(' :: ')
"#
        .replace("@PAD@", &pad)
    );
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    let first = engine.eval_script(&script).expect("setup");
    assert_eq!(
        first,
        concat!(
            "G1:7,7:7:7 :: M:true,true,1,plainAsync,TypeError,true,object,true,1,",
            "plainGen,TypeError,true,object,true,1,plainAsyncGen,TypeError,",
            "true,true,true :: A:R,9:1|4"
        )
    );
    let mut chunks = Vec::new();
    for name in [
        "plainAsync",
        "plainGen",
        "plainAsyncGen",
        "Sub.prototype.am",
        "Sub.prototype.gm",
        "Sub.prototype.agm",
    ] {
        let value = engine.eval_value(name).expect(name);
        let id = value.as_object().expect(name);
        let vm = &engine.realm().vm;
        let chunk = crate::vm::upvalue::closure_chunk_of_id(vm, id).expect("chunk");
        assert!(
            matches!(
                vm.chunks.get(chunk).expect("chunk").storage,
                crate::compiler::bytecode::ChunkStorage::Lazy(_)
            ),
            "{name}"
        );
        chunks.push(chunk);
    }
    let second = r#"(async () => {
        const results = [];
        results.push(await plainAsync(9));
        results.push(await plainArrow(6, 2));
        const gen = plainGen(7, 3);
        results.push(gen.next().value + '+' + gen.next().value);
        results.push(await sub.am(8, 3));
        results.push(sub.gm(9, 3).next().value);
        const agm = sub.agm(11, 3, 3);
        results.push((await agm.next()).value);
        results.push(await Sub.sm(12));
        results.push(Sub.sg(13).next().value);
        let sum = 0;
        for await (const y of plainAsyncGen(23)) sum += y;
        results.push(String(sum));
        results.push(await obj.am(10, 15));
        const oagm = obj.agm(16, 10);
        results.push((await oagm.next()).value);
        globalThis.secondOut = results.join('|');
    })()"#;
    engine.eval_script(second).expect("invoke");
    assert_eq!(
        engine.eval_script("secondOut").expect("secondOut"),
        concat!(
            "9|6+2|7+3|abase:base:8:3|gbase+base:9:3|",
            "base:11:3+base:12:3|st:12|sg:13|24|10+15|16+10"
        )
    );
    let vm = &engine.realm().vm;
    for chunk in chunks {
        assert!(matches!(
            vm.chunks.get(chunk).expect("chunk").storage,
            crate::compiler::bytecode::ChunkStorage::Resident(_)
        ));
    }
    let am = engine.eval_script("sub.am.toString()").expect("am text");
    assert!(am.starts_with("async am(x)"));
    let agm = engine.eval_script("sub.agm.toString()").expect("agm text");
    assert!(agm.starts_with("async *agm(x)"));
    let tdz = format!(
        "{prefix}\n{}",
        r#"
globalThis.tdzResult = 'none';
async function tdz() {
    @PAD@ return x;
}
tdz().catch((e) => { globalThis.tdzResult = e.name; });
let x = 1;
0
"#
        .replace("@PAD@", &pad)
    );
    let mut tdz_engine = crate::Engine::new().expect("tdz engine");
    tdz_engine.realm_mut().vm.enable_lazy_compilation(256);
    tdz_engine.eval_script(&tdz).expect("tdz");
    assert_eq!(
        tdz_engine.eval_script("tdzResult").expect("tdz result"),
        "ReferenceError"
    );
    for source in [
        "async function bad() {\n    @PAD@ return await;\n}",
        "function* bad() {\n    @PAD@ var yield = 1;\n}",
    ] {
        let bad = format!("{prefix}\n{}", source.replace("@PAD@", &pad));
        let mut syntax_engine = crate::Engine::new().expect("syntax engine");
        syntax_engine.realm_mut().vm.enable_lazy_compilation(256);
        let error = syntax_engine
            .eval_script(&bad)
            .expect_err("early syntax error");
        assert_eq!(error.kind, crate::error::ErrorKind::SyntaxError);
    }
}

#[cfg(feature = "preparse_all")]
#[test]
fn preparse_all_keeps_iifes_eager_and_defers_small_scripts_evals_and_nested() {
    let mut iife = crate::Engine::new().expect("engine");
    assert_eq!(
        iife.eval_script("(function () { return 1; })()")
            .expect("iife"),
        "1"
    );
    assert_eq!(iife.realm().vm.lazy_run_stats().0, 0);

    let mut script = crate::Engine::new().expect("engine");
    assert_eq!(
        script
            .eval_script("function f() { return 2; } f()")
            .expect("script"),
        "2"
    );
    assert_eq!(script.realm().vm.lazy_run_stats().0, 1);
    assert_eq!(script.realm().vm.lazy_run_stats().1, 1);

    let mut indirect = crate::Engine::new().expect("engine");
    assert_eq!(
        indirect
            .eval_script("(0, eval)('function g() { return 3; } g()')")
            .expect("indirect"),
        "3"
    );
    assert!(indirect.realm().vm.lazy_run_stats().0 >= 1);
    assert!(indirect.realm().vm.lazy_run_stats().1 >= 1);

    let mut direct = crate::Engine::new().expect("engine");
    assert_eq!(
        direct
            .eval_script("let x = 4; eval('function h() { return x; } h()')")
            .expect("direct"),
        "4"
    );
    assert!(direct.realm().vm.lazy_run_stats().0 >= 1);
    assert!(direct.realm().vm.lazy_run_stats().1 >= 1);

    let mut nested = crate::Engine::new().expect("engine");
    assert_eq!(
        nested
            .eval_script(
                "function outer() { function inner() { return 5; } return inner(); } outer()"
            )
            .expect("nested"),
        "5"
    );
    assert_eq!(nested.realm().vm.lazy_run_stats().0, 2);
    assert_eq!(nested.realm().vm.lazy_run_stats().1, 2);
}
