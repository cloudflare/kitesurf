// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for writing and loading stored scripts.

use super::format::{HEADER_WORDS, Header, Layout, RECORD_EAGER, RECORD_WORDS, Record};
use super::*;
use crate::compiler::bytecode::{ChunkBody, InlineCache};
use crate::error::{JsError, Span};
use crate::module::runtime::{ModuleRuntime, ModuleSource, ModuleSourceLoader};
use crate::realm::{Realm, RealmOptions};
use crate::value::{ChunkId, Value};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

const HASH: SourceHash = [7; 32];
const URL: &str = "https://example.test/a.js";

/// One script for each part of the language that the loader could get wrong. All of them end in
/// a string that depends on the functions in them.
const SCRIPTS: &[(&str, &str)] = &[
    (
        "toString",
        "function  f ( a,b ) { return a /* é */ }\n var o = { m ( ) { }, get  g() { return 1 }, \
         async  *h() {}, ['x' + 1] : x=>x };\n class  A  { constructor ( ) { } s () { } }\n \
         [f, o.m, Object.getOwnPropertyDescriptor(o, 'g').get, o.h, o.x1, A, A.prototype.s, \
         class B extends A { }, function(){}].join('\\n')",
    ),
    (
        "name and length",
        "function f(a, b = 1, c) {} var g = (x, y) => {}, o = { m(a) {}, set s(v) {}, 1: () => 1 };\
         class C { static k(a, b, c) {} #p() {} static n(o) { return o.#p.name } }\
         [f.name, f.length, g.name, g.length, o.m.name, o.m.length, o[1].name, C.name, C.length, \
         C.k.name, C.k.length, C.n(new C), (function(){}).name, (class {}).name, \
         Object.getOwnPropertyDescriptor(o, 's').set.name, Object.getOwnPropertyNames(f)].join()",
    ),
    (
        "direct eval and with",
        "var out = []; function f(a) { let b = 2; { const c = 3; eval('var d = a + b + c'); } \
         return d + eval('(function(){ return a * b + d })()') } out.push(f(1));\
         function g(o) { with (o) { return (function() { return p + eval('p') })() } }\
         out.push(g({ p: 5 })); function h() { 'use strict'; eval('var z = 1'); \
         return typeof z } out.push(h()); function n() { return eval('new.target') === n } \
         out.push(new n() instanceof n, (() => eval('typeof this'))()); out.join()",
    ),
    (
        "class fields and private names",
        "var log = []; class A { #x = log.push('x'); y = this.#x + 1; static #n = 0; \
         static z = A.#n++; ['c' + 'd'] = () => this.y; #m() { return this.#x } \
         get #g() { return this.#m() * 10 } set #g(v) { this.#x = v } \
         t() { this.#g = 7; return this.#g } static has(o) { return #x in o } \
         static { log.push('static ' + A.#n) } } \
         class B extends A { #x = 'own'; r() { return this.#x + super.t() } } \
         class D extends A { w = 1 } class E extends D {} \
         var b = new B; [b.y, b.cd(), b.r(), A.has(b), A.has({}), new E().w, new E(1).y, log].join()",
    ),
    (
        "constructors",
        "class P { constructor(...a) { this.a = a; this.t = new.target.name } } \
         class Q extends P {} class R extends Q { f = this.a.length } class S extends R { \
         constructor(x) { super(x, x); this.s = super.constructor === R } } \
         class T extends P { constructor() { } } \
         var bad = []; for (var F of [T, () => 1, { m() {} }.m]) try { new F } \
         catch (e) { bad.push(e.name) } try { P() } catch (e) { bad.push(e.name) } \
         function U(a) { this.u = a } U.prototype.v = 3; \
         [new Q(1, 2).a, new Q().t, new R(1, 2, 3).f, new S(4).a, new S(4).s, new U(9).u, \
         new U().v, Reflect.construct(P, [1], S) instanceof S, bad].join()",
    ),
    (
        "getters and setters",
        "var o = { _v: 1, get v() { return this._v }, set v(x) { this._v = x * 2 } }; o.v = 4; \
         class C { static get [`a${1}`]() { return super.toString === Function.prototype.toString } \
         } [o.v, C.a1, Object.keys(o)].join()",
    ),
    (
        "template objects",
        "function tag(s) { return s } function one() { return tag`a${1}\\u0041\\x` } \
         function two() { return tag`a${1}\\u0041\\x` } \
         [one() === one(), one() === two(), one().raw, one()[1] === undefined, \
         Object.isFrozen(one()), `x${1}y${one()[0]}`].join()",
    ),
    (
        "generators",
        "var log = []; function* g(a = log.push('a'), { b } = { b: 2 }, ...c) { \
         log.push('body'); try { var x = yield a; yield* [x, b, ...c]; } finally { log.push('f') } \
         } var i = g(undefined, undefined, 8); log.push('made'); \
         var r = [i.next().value, i.next('x').value, i.next().value, i.next().value, \
         i.return(5).value]; class K { *[Symbol.iterator]() { yield* arguments; yield this.k } \
         k = 1 } function* bad(a = null.x) {} try { bad() } catch (e) { log.push(e.name) } \
         [r, [...new K], log, g.prototype.__proto__ === (function*(){}).prototype.__proto__].join()",
    ),
    (
        "async functions",
        "var log = []; async function f(a, b = a + 1) { log.push('start'); \
         const c = await b; log.push('after ' + c); return [...arguments].length } \
         async function* ag(n = 2) { while (n--) yield n } \
         var o = { async m() { for await (const v of ag()) log.push(v); return this === o }, \
         a: async x => { throw x } }; f(1).then(v => log.push('len ' + v)); \
         o.m().then(v => log.push(v)); o.a('no').catch(e => log.push(e)); \
         (async ({ q }) => q)().catch(e => log.push(e.name)); \
         ({ toString() { return log.join() } })",
    ),
    (
        "default parameters",
        "var x = 'outer'; function f(a = x, b = () => a, c = b() + '!') { var x = 'in'; \
         a = 'changed'; return [a, b(), c, x].join('-') } \
         function g(a, a2 = arguments.length, [b, ...c] = 'xyz', { d: { e = 5 } = {} } = {}) { \
         return [a, a2, b, c, e].join('-') } [f(), f(1), g(), g(1, undefined, [7, 8])].join()",
    ),
    (
        "arguments",
        "function m(a, b) { arguments[0] = 9; b = 8; return [a, arguments[1], arguments.length] } \
         function s(a) { 'use strict'; arguments[0] = 9; return [a, arguments.length] } \
         function c() { return (() => arguments[1])() } function n() { return arguments.callee === n }\
         function many() { return [].slice.call(arguments, 2).join('') } \
         [m(1, 2, 3), m(1), s(1, 2), c(3, 4), n(), many(1, 2, 3, 4, 5), \
         many.apply(null, [...'abcdef'])].join()",
    ),
    (
        "labelled and block functions",
        "var out = [typeof b, typeof c]; l: function lab() { return 'lab' } { out.push(b()); \
         function b() { return 'b' } } if (true) function c() { return 'c' } \
         switch (1) { case 0: function d() { return 'd' } default: out.push(d()) } \
         a: for (var i = 0; i < 3; i++) for (;;) { if (i == 1) break a; continue a } \
         (function() { 'use strict'; { function inner() {} } out.push(typeof inner) })(); \
         out.push(lab(), b(), c(), i); out.join()",
    ),
    (
        "constants",
        "function f() { return [1.5, -0, 1e300, 123456789012345678901234567890n, -5n, 'é', \
         '\\u{1F600}', '\\uD800', 'long enough to be a string of its own', 0x7fffffff, \
         4294967296, NaN, null, true] } function g() { return 1 / f()[1] } \
         function h(x) { return x + 1.25 - 'q' + (x + 'tail') + (3000000000 * x) } \
         [f().map(v => typeof v + String(v)), f()[7].charCodeAt(0), g(), h(2), /a+(?<n>b)/gi.exec('xAAb')]\
         .join()",
    ),
    (
        "switch tables",
        "var long = 'x'.repeat(70); function f(v) { switch (v) { case 'a': return 1; case '': return 2; \
         case 'Identifier': return 3; case 'é': return 4; case '\\u03b1\\u03b2': return 5; \
         case 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx': return 6; \
         case 0: return 7; case 1.5: return 8; case -7: return 9; case 4294967296: return 10; \
         case null: return 11; case true: return 12; case 'Identifie': return 13 } return 'none' } \
         ['a', '', 'Ident' + 'ifier', 'é', '\\u03b1' + '\\u03b2', long, -0, 1.5, -7, 2 ** 32, null, \
         true, 'xIdentifiex'.slice(1, -1), 'b', 2, NaN, undefined, long + 'x', '0'].map(f).join()",
    ),
    (
        "private members of classes that run twice",
        "function make(n) { return class { #a = n; #b() { return this.#a * 2 } get #c() { return this.#b() } \
         sum(o) { return this.#a + o.#a + this.#c } static has(o) { return #a in o } set(v) { this.#a = v } } } \
         var A = make(1), B = make(2), out = []; for (var i = 0; i < 3; i++) { var a = new A, b = new B; \
         a.set(i); out.push(a.sum(a), b.sum(b), A.has(a), A.has(b), B.has(b)); \
         try { a.sum(b) } catch (e) { out.push(e.name) } } out.join()",
    ),
    (
        "names from where a function is defined",
        "var f = () => 1, o = { a: function() {}, b: class {}, ['c' + 1]: () => 2 }; let { d = () => 3 } = {}; \
         class C { e = () => 4; static f = function() {} } var g; g = function() {}; \
         [f.name, o.a.name, o.b.name, o.c1.name, d.name, new C().e.name, C.f.name, g.name, \
         (() => 5).name, f.hasOwnProperty('name')].join()",
    ),
    (
        "try, finally and closures",
        "var log = []; function f(n) { for (let i = 0; i < 3; i++) { try { if (i == n) throw i; \
         log.push(() => i) } catch ({ message = 'm' }) { log.push(() => message); continue } \
         finally { log.push(() => 'f' + i) } } return (() => { try { return 'r' } finally { n++ } })() \
         + n } var r = f(1); [r, log.map(g => g())].join()",
    ),
    (
        "globals and hoisting",
        "var before = typeof later + typeof v; function later() { return ++count } var v = 1, count = 0; \
         let lex = later(); const { a, b: [c] } = { a: 1, b: [2] }; undeclared = 3; \
         [before, lex, a, c, undeclared, globalThis.count, typeof missing, 'lex' in globalThis, \
         delete undeclared, (() => { try { tdz; let tdz } catch (e) { return e.name } })()].join()",
    ),
    (
        "nesting",
        "function a() { return function b() { return () => { function c() { return class { \
         static d() { return { e: () => [a.name, b.name, c.name].join('') } } } } return c } } } \
         a()()()().d().e() + a()()().toString().length",
    ),
];

fn source(text: &str) -> Source<'_> {
    Source {
        text,
        hash: HASH,
        module: false,
    }
}

fn stored(text: &str) -> StoredFile {
    let bytes = write(&source(text), WriteOptions::default());
    StoredFile::from_bytes(bytes.expect("a script that can be stored"))
}

/// A file without any function that has a stub.
fn top_level_only(text: &str) -> StoredFile {
    let nothing = |_: Span| false;
    let options = WriteOptions {
        only: Some(&nothing),
        ..WriteOptions::default()
    };
    StoredFile::from_bytes(write(&source(text), options).expect("a script that can be stored"))
}

fn load(vm: &mut Vm, file: StoredFile, text: &str) -> Result<ChunkId, JsError> {
    // SAFETY: the tests only change the header of a file.
    unsafe { vm.load_stored(&source(text), file, Some(URL)) }
}

fn text_of(vm: &mut Vm, value: Value) -> Result<String, JsError> {
    crate::finish_job(vm, &mut DefaultHost, value, 4096)?;
    let text = crate::vm::ops::to_string_value_with_host(vm, &mut DefaultHost, value)?;
    let id = text.as_string().expect("a string");
    Ok(vm.heap.strings.to_rust_string_lossy(id))
}

fn run(vm: &mut Vm, file: StoredFile, text: &str) -> Result<String, JsError> {
    let chunk = load(vm, file, text)?;
    let this = Value::from_object(vm.global_object.expect("global object"));
    let value = vm.execute_chunk(chunk, this, &[], &mut DefaultHost)?;
    text_of(vm, value)
}

fn run_stored(text: &str) -> Result<String, JsError> {
    run(&mut fresh_vm(), stored(text), text)
}

/// Pages defer functions, which also selects the compiler that the writer uses.
fn run_usual(text: &str) -> Result<String, JsError> {
    let mut vm = fresh_vm();
    vm.enable_lazy_compilation(512);
    let value = vm.eval_source_named(&mut DefaultHost, text, Some(URL))?;
    text_of(&mut vm, value)
}

fn fresh_vm() -> Vm {
    Realm::new().expect("realm").vm
}

fn body(vm: &Vm, id: ChunkId) -> &ChunkBody {
    let entry = vm.chunks.get(id).expect("chunk");
    entry.as_resident().expect("resident chunk")
}

#[test]
fn stored_scripts_give_the_usual_results() {
    for (area, source) in SCRIPTS {
        let usual = run_usual(source).unwrap_or_else(|error| panic!("{area}: {error}"));
        assert_eq!(run_stored(source).expect(area), usual, "{area}");
        let part = run(&mut fresh_vm(), top_level_only(source), source);
        assert_eq!(part.expect(area), usual, "{area}, compiled when called");
    }
}

/// Loads every function and compares it with what the compiler made, field by field. Chunks
/// have other numbers in the two, so the walk follows the child links.
#[test]
fn loaded_functions_equal_the_compiled_ones() {
    for (area, source) in SCRIPTS {
        let mut compiled = Vm::new();
        let program = crate::parser::parse_script(source, &mut compiled.atoms, false);
        let root = crate::compiler::compile_script(
            &program.expect("parse"),
            &mut compiled.heap,
            &mut compiled.atoms,
            &mut compiled.chunks,
            false,
        );
        let mut loaded = Vm::new();
        // Other names first, so that equal numbers cannot hide a wrong table.
        for name in ["zz", "a", "one more", "log"] {
            loaded.intern(name);
        }
        let copy = load(&mut loaded, stored(source), source).expect("load");
        let mut last = 0;
        while last < loaded.chunks.len() {
            last += 1;
            let id = core::num::NonZeroU32::new(last as u32).map(ChunkId::new);
            ensure_loaded(&mut loaded, id.expect("not zero")).expect("load");
        }
        let mut pairs = vec![(root.expect("compile"), copy)];
        let mut functions = 0;
        while let Some((left, right)) = pairs.pop() {
            functions += 1;
            let what = format!("{area}, function {functions}");
            compare(&compiled, left, &loaded, right, &what);
            let children = body(&loaded, right).child_chunks.iter().copied();
            pairs.extend(
                body(&compiled, left)
                    .child_chunks
                    .iter()
                    .copied()
                    .zip(children),
            );
        }
        assert_eq!(functions, compiled.chunks.len(), "{area}");
        assert_eq!(functions, loaded.chunks.len(), "{area}");
    }
}

fn compare(a: &Vm, left: ChunkId, b: &Vm, right: ChunkId, what: &str) {
    let (x, y) = (body(a, left), body(b, right));
    let name = |vm: &Vm, atom| {
        let raw = crate::vm::private_raw_atom(atom);
        let text = vm.atoms.resolve(raw.unwrap_or(atom)).map(str::to_owned);
        (raw.is_some(), text)
    };
    let constant = |vm: &Vm, value: Value| {
        if let Some(id) = value.as_string() {
            return format!("string {:?}", vm.heap.string_code_units(id));
        }
        match value.as_bigint() {
            Some(id) => format!("bigint {:?}", vm.heap.bigint(id)),
            None => format!("{:x}", value.to_bits()),
        }
    };
    let caches = |vm: &Vm, ics: &[InlineCache]| {
        let parts = |ic: &InlineCache| (name(vm, ic.atom), ic.shape, ic.slot_or_pic, ic.aux);
        ics.iter().map(parts).collect::<Vec<_>>()
    };
    assert_eq!(name(a, x.name), name(b, y.name), "{what}: name");
    assert_eq!(x.flags, y.flags, "{what}: flags");
    assert_eq!(x.code, y.code, "{what}: code");
    let numbers = |body: &ChunkBody| {
        let counts = [body.param_count, body.length, body.max_regs];
        (counts, body.expected_slots, body.ctor_samples)
    };
    assert_eq!(numbers(x), numbers(y), "{what}: numbers");
    let constants = |vm, body: &ChunkBody| {
        let all = body.consts.iter().map(|&value| constant(vm, value));
        all.collect::<Vec<_>>()
    };
    assert_eq!(constants(a, x), constants(b, y), "{what}: constants");
    let atoms = |vm, body: &ChunkBody| {
        let all = body.atoms.iter().map(|&atom| name(vm, atom));
        all.collect::<Vec<_>>()
    };
    assert_eq!(atoms(a, x), atoms(b, y), "{what}: atoms");
    assert_eq!(caches(a, &x.ics), caches(b, &y.ics), "{what}: caches");
    assert_eq!(x.upvalues, y.upvalues, "{what}: upvalues");
    assert_eq!(x.handlers, y.handlers, "{what}: handlers");
    assert_eq!(x.source_span, y.source_span, "{what}: source span");
    assert_eq!(x.text_span, y.text_span, "{what}: text span");
    assert_eq!(
        x.child_chunks.len(),
        y.child_chunks.len(),
        "{what}: children"
    );
    assert_eq!(
        name(a, x.inferred_name),
        name(b, y.inferred_name),
        "{what}: inferred name"
    );
    assert_eq!(x.spans, y.spans, "{what}: spans");
    assert_eq!(x.body_start, y.body_start, "{what}: start of the body");
}

/// A stub in a file would run a function of another script.
#[test]
fn the_writer_notices_deferred_functions() {
    let text = "function f() { return 1 }";
    let mut vm = Vm::new();
    let run = |vm: &mut Vm| {
        crate::vm::lazy::compile_script_chunk(vm, text).expect("compile");
        super::write::has_deferred(vm)
    };
    assert!(!run(&mut vm));
    vm.enable_lazy_compilation_forced();
    assert!(run(&mut vm));
}

#[test]
fn equal_scripts_give_equal_bytes() {
    for (area, text) in SCRIPTS {
        let write = || write(&source(text), WriteOptions::default()).expect(area);
        assert_eq!(write(), write(), "{area}");
    }
}

/// The text has the right length but holds no script, so nothing can have parsed it.
#[test]
fn a_stored_script_runs_without_its_text() {
    for (area, text) in SCRIPTS {
        if matches!(*area, "toString" | "nesting" | "direct eval and with") {
            continue;
        }
        let blank = "(".repeat(text.len());
        let result = run(&mut fresh_vm(), stored(text), &blank);
        assert_eq!(result.expect(area), run_usual(text).expect(area), "{area}");
    }
    let text = "function f() { return 1 } f() + String(f)";
    let blank = "(".repeat(text.len());
    let result = run(&mut fresh_vm(), stored(text), &blank);
    assert_eq!(result.expect("run"), format!("1{}", "(".repeat(25)));
}

#[test]
fn functions_names_and_strings_arrive_at_the_first_call() {
    let source = "function outer(p) { var word = 'only in outer'; \
                  function qInner() { return [onlyInInner, 1, 2] } return [p, word, qInner] } \
                  function other() { return function deep() { return [unusedName, 1, 2] } } 1";
    let mut vm = fresh_vm();
    let chunk = load(&mut vm, stored(source), source).expect("load");
    vm.execute_chunk(chunk, Value::UNDEFINED, &[], &mut DefaultHost)
        .expect("top level");
    let known = |vm: &mut Vm, name: &str| {
        let count = vm.atoms.live_len();
        vm.intern(name);
        vm.atoms.live_len() == count
    };
    assert_eq!(vm.stored_counts().functions, 1);
    assert!(!known(&mut vm, "qInner"));
    let outer = vm.intern("outer");
    let outer = vm.global_binding(outer).expect("outer").value;
    for _ in 0..2 {
        vm.call_value(outer, Value::UNDEFINED, &[], &mut DefaultHost)
            .expect("call");
        assert_eq!(vm.stored_counts().functions, 2);
    }
    assert!(known(&mut vm, "qInner"));
    assert!(!known(&mut vm, "onlyInInner"));
    assert!(!known(&mut vm, "unusedName"));
}

/// Messages quote the source, stacks have positions, and a page can read both at once.
#[test]
fn errors_have_their_words_and_positions() {
    let mut catching = String::from("var out = []; var o = { p: {} }, list = [1];\n");
    for body in [
        "o.p.q()",
        "o . missing\n.deep",
        "new (o.p)",
        "for (const x of o.p) ;",
        "const { a: { b } } = o",
        "[...o.p]",
        "(0, function named() { throw new Error('é') })()",
        "list.map(() => { undefinedName })",
        "new class A { x = o.q.r }",
        "class B extends Object { constructor() { this.x } } new B",
        "[...(function* g({ a } = null) {})()]",
        "[...(function* g(a = 1) { yield a; a() })()]",
        "JSON.parse('{')",
        "let t = u; let u",
    ] {
        catching += &format!("try {{ {body} }} catch (e) {{ out.push(e.stack) }}\n");
    }
    catching += "out.join('\\n')";
    let usual = run_usual(&catching).expect("usual");
    assert!(usual.contains("o.p.q is not a function"), "{usual}");
    assert_eq!(run_stored(&catching).expect("stored"), usual);
    let part = run(&mut fresh_vm(), top_level_only(&catching), &catching);
    assert_eq!(part.expect("part"), usual);
    for text in [
        "null.x",
        "'é'; function f() { return [1].map(() => { null.z }) } f()",
        "let a = 1; a();",
        "function f() { throw new Error('thrown by the page') } f()",
    ] {
        let usual = run_usual(text).expect_err("throws");
        assert_eq!(run_stored(text).expect_err("throws"), usual, "{text}");
    }
}

/// A long script without functions does not keep its text, and then its lines are not known.
#[test]
fn texts_are_kept_as_usual() {
    for text in [
        format!("'{}'; new Error('x').stack", "\\n".repeat(40_000)),
        format!(
            "'{}';\nclass A {{ x = new Error('x').stack }} new A().x",
            "-".repeat(70_000)
        ),
        format!(
            "'{}';\nfunction f() {{ return new Error('x').stack }} f()",
            "-".repeat(70_000)
        ),
    ] {
        assert_eq!(
            run_stored(&text).expect("run"),
            run_usual(&text).expect("run")
        );
    }
}

#[test]
fn stacks_name_the_functions_and_the_url() {
    let source = "function a() { return function b() { return (() => new Error('m'))() } } \
                  a()().stack";
    let stack = run_stored(source).expect("stack");
    assert_eq!(stack, run_usual(source).expect("stack"));
    assert_eq!(stack.matches(URL).count(), 3, "{stack}");
}

/// Two pages take turns with one file. A template object, a cached lookup or a loaded function
/// of one must not reach the other.
#[test]
fn pages_share_a_file_but_nothing_else() {
    let text = "var seen = [], name = 0; function f(o) { seen.push((s => s)`t`); return o.x + name } \
                function g() { return () => f({ y: 0, x: 'y' }) } 0";
    let file = stored(text);
    let mut pages = [fresh_vm(), fresh_vm(), fresh_vm()];
    for vm in &mut pages {
        run(vm, file.clone(), text).expect("top level");
    }
    for round in 0..3 {
        for (page, vm) in pages.iter_mut().enumerate() {
            let call = format!(
                "name = {page}; f({{ x: {round} }}); g()() + seen.length + \
                                (seen[0] === seen[seen.length - 1])"
            );
            let value = vm.eval_source(&call, &mut DefaultHost).expect("call");
            let expected = format!("y{page}{}true", 2 * round + 2);
            assert_eq!(text_of(vm, value).expect("text"), expected);
        }
    }
    let threads = [file.clone(), file].map(|file| {
        std::thread::spawn(move || {
            let mut vm = fresh_vm();
            run(&mut vm, file, text).map(|_| vm.stored_counts().scripts)
        })
    });
    for thread in threads {
        assert_eq!(thread.join().expect("thread"), Ok(1));
    }
}

/// The same script twice in one page has functions of its own each time.
#[test]
fn a_script_can_run_twice_in_a_page() {
    let text = "var last; var same = last === f; last = f; function f() { return f`x` } \
                f = s => s; same + ',' + (last() === last())";
    let mut vm = fresh_vm();
    let file = stored(text);
    for _ in 0..2 {
        assert_eq!(run(&mut vm, file.clone(), text).expect("run"), "false,true");
    }
}

/// Everything that no root names is freed between any two steps. What the loader remembers
/// across calls has to survive that.
#[test]
fn collections_between_calls_free_nothing_in_use() {
    let source = "var shared = 'a string of the top level'; \
                  function a() { return shared + ' and a string of functions' + 77n } \
                  function b() { return (() => 'a string of functions' + 77n + propertyName)() } \
                  var propertyName = 'v', o = { propertyName: 1, m() { return this.propertyName } }; 0";
    let mut vm = fresh_vm();
    vm.pin_bootstrap_atoms();
    run(&mut vm, stored(source), source).expect("top level");
    for (call, expected) in [
        (
            "a()",
            "a string of the top level and a string of functions77",
        ),
        ("b()", "a string of functions77v"),
        ("o.m()", "1"),
        (
            "a() + b.toString().length",
            "a string of the top level and a string of functions7778",
        ),
    ] {
        for index in 0..200 {
            vm.intern(&format!("garbage {index}"));
        }
        vm.collect_garbage(&mut DefaultHost);
        assert!(vm.reclaim_atoms(0) > 0);
        for index in 0..200 {
            vm.intern(&format!("reuses the slots {index}"));
            vm.heap
                .strings
                .intern_str(&format!("reuses the slots {index}"));
        }
        let value = vm.eval_source(call, &mut DefaultHost).expect(call);
        assert_eq!(text_of(&mut vm, value).expect(call), expected, "{call}");
    }
}

#[test]
fn a_file_that_does_not_fit_only_costs_time() {
    let text = "function f() { return () => 'ran' } f()()";
    let bytes = write(&source(text), WriteOptions::default()).expect("write");
    let changed = |at: usize| {
        let mut bytes = bytes.clone();
        bytes[at] ^= 1;
        bytes
    };
    for (bytes, expected) in [
        (bytes.clone(), None),
        (Vec::new(), Some(Refused::Format)),
        (changed(0), Some(Refused::Format)),
        (changed(4), Some(Refused::Options)),
        (changed(8), Some(Refused::Build)),
        (changed(40), Some(Refused::Source)),
        (changed(72), Some(Refused::Source)),
        (bytes[..bytes.len() - 1].to_vec(), Some(Refused::Length)),
        ([&bytes[..], b"?"].concat(), Some(Refused::Length)),
    ] {
        let mut vm = fresh_vm();
        let file = StoredFile::from_bytes(bytes);
        assert_eq!(vm.check_stored(&source(text), &file).err(), expected);
        assert_eq!(
            run(&mut vm, file, text).expect("run"),
            "ran",
            "{expected:?}"
        );
        assert!(expected.is_none() || vm.stored_counts().compiled == 0);
    }
    // A script that does not compile reports its own error.
    let error = run(&mut fresh_vm(), stored("1"), "function f( {").expect_err("syntax");
    assert_eq!(error, run_usual("function f( {").expect_err("syntax"));
    assert!(write(&source("let a; let a"), WriteOptions::default()).is_err());
}

/// The first call of a function that was left out compiles the script, and no other call does.
#[test]
fn functions_that_were_left_out_are_compiled_once() {
    let text = "function used(a) { return [a, () => a + 'literal', later] } \
                function later() { return ['literal', used.name, () => used(1)] } \
                used(1)[1]()";
    let ran = |span: Span| text[span.start as usize..].starts_with("function used");
    let options = WriteOptions {
        only: Some(&ran),
        ..WriteOptions::default()
    };
    let file = StoredFile::from_bytes(write(&source(text), options).expect("write"));
    let mut vm = fresh_vm();
    let chunk = load(&mut vm, file, text).expect("load");
    vm.execute_chunk(chunk, Value::UNDEFINED, &[], &mut DefaultHost)
        .expect("run");
    // The arrow function inside was not in the list.
    assert_eq!(vm.stored_counts().compiled, 1);
    let later = vm.intern("later");
    let later = vm.global_binding(later).expect("later").value;
    for _ in 0..2 {
        let value = vm.call_value(later, Value::UNDEFINED, &[], &mut DefaultHost);
        let value = value.expect("call");
        let text = text_of(&mut vm, value).expect("text");
        assert_eq!(text, "literal,used,() => used(1)");
        assert_eq!(vm.stored_counts().compiled, 1);
    }
}

#[test]
fn proposal_syntax_needs_the_option_on_both_sides() {
    let text = "function f() { return import.defer('./x').then } 1";
    assert!(write(&source(text), WriteOptions::default()).is_err());
    let options = WriteOptions {
        proposals: true,
        only: None,
    };
    let file = StoredFile::from_bytes(write(&source(text), options).expect("write"));
    assert_eq!(
        fresh_vm().check_stored(&source(text), &file),
        Err(Refused::Options)
    );
    let realm = Realm::with_options(RealmOptions::with_proposals());
    let mut vm = realm.expect("realm").vm;
    assert_eq!(vm.check_stored(&source(text), &file), Ok(()));
    assert_eq!(run(&mut vm, file, text).expect("run"), "1");
}

#[test]
fn the_test_mode_really_loads_scripts() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    vm.store_every_script();
    let before = vm.stored_counts().functions;
    let source = "function f() { return () => 5 } f()()";
    assert_eq!(engine.eval_script(source).expect("run"), "5");
    assert_eq!(engine.realm().vm.stored_counts().functions, before + 3);
}

/// The segment is a table of the test here, and a `memory.init` in Wasm.
#[test]
fn a_segment_works_like_bytes() {
    static FILE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    unsafe extern "C" fn take(to: *mut u8, from: u32, length: u32) {
        let file = FILE.get().expect("file");
        let part = &file[from as usize..][..length as usize];
        // SAFETY: the caller has room for `length` bytes at `to`.
        unsafe { core::ptr::copy_nonoverlapping(part.as_ptr(), to, part.len()) }
    }
    let (area, text) = SCRIPTS[0];
    let write = || write(&source(text), WriteOptions::default()).expect(area);
    let bytes = FILE.get_or_init(write);
    // SAFETY: `take` copies from a file of this length and checks the range.
    let file = unsafe { StoredFile::from_segment(take, bytes.len() as u32) };
    let mut vm = fresh_vm();
    assert_eq!(vm.check_stored(&source(text), &file), Ok(()));
    let result = run(&mut vm, file, text).expect(area);
    assert_eq!(result, run_usual(text).expect(area));
}

fn words_of(bytes: &[u8]) -> Vec<u32> {
    let (words, _) = bytes.as_chunks::<4>();
    words.iter().map(|&word| u32::from_le_bytes(word)).collect()
}

/// Calls recognize an implicit constructor by its code, so it must not be a stub.
#[test]
fn implicit_constructors_come_with_their_parent() {
    let text = "class A {} class B extends A {} function long() { return [1, 2, 3, 4] } 0";
    let bytes = write(&source(text), WriteOptions::default()).expect("write");
    let header = Header::from_words(&words_of(&bytes[..HEADER_WORDS * 4])).expect("header");
    let layout = Layout::new(&header.counts);
    let words = words_of(&bytes[layout.records..layout.upvalues]);
    let records = words.as_chunks::<RECORD_WORDS>().0.iter();
    let records: Vec<Record> = records.map(Record::from_words).collect();
    assert_eq!(records.len(), 4);
    let derived = crate::compiler::bytecode::ChunkFlags::DERIVED_CTOR;
    for record in &records[1..] {
        let long = record.source_span.start as usize == text.find("function").expect("long");
        assert_eq!(record.has(RECORD_EAGER), !long);
        assert!(record.flags & derived == 0 || record.code_len == 2);
    }
}

#[test]
fn records_and_headers_survive_their_words() {
    let words: [u32; RECORD_WORDS] = core::array::from_fn(|index| 0x0123_4567 * (index as u32 + 1));
    assert_eq!(Record::from_words(&words).to_words(), words);
    let bytes = write(&source("f('x' + y)"), WriteOptions::default()).expect("write");
    let words = words_of(&bytes[..HEADER_WORDS * 4]);
    let header = Header::from_words(&words).expect("header");
    assert_eq!(header.to_words(), words);
    assert_eq!(header.build, BUILD);
    assert_eq!(Layout::new(&header.counts).end, bytes.len());
}

/// Hands out modules, with files if there are any.
#[derive(Default)]
struct Modules(Vec<(String, ModuleSource)>);

impl Modules {
    fn new(modules: &[(&str, &str)], file: impl Fn(&str) -> Option<StoredFile>) -> Self {
        let modules = modules.iter().map(|&(url, text)| {
            let source = match file(text) {
                // SAFETY: `write` made the file.
                Some(file) => ModuleSource::Stored(unsafe { StoredModule::new(text, HASH, file) }),
                None => ModuleSource::Source(text.to_owned()),
            };
            (url.to_owned(), source)
        });
        Self(modules.collect())
    }
}

impl ModuleSourceLoader for Modules {
    fn resolve_specifier(
        &mut self,
        specifier: &str,
        _referrer: Option<&str>,
        _mod_type: Option<&str>,
    ) -> Result<String, JsError> {
        Ok(specifier.to_owned())
    }

    fn load_source(&mut self, url: &str, _mod_type: Option<&str>) -> Result<ModuleSource, JsError> {
        let found = self.0.iter().find(|(name, _)| name == url);
        found.map(|(_, source)| source.clone()).ok_or_else(|| {
            JsError::new(
                crate::error::ErrorKind::TypeError,
                format!("no module {url}"),
            )
        })
    }
}

fn module_file(text: &str, only: Option<&dyn Fn(Span) -> bool>) -> Option<StoredFile> {
    let source = Source {
        module: true,
        ..source(text)
    };
    let options = WriteOptions {
        only,
        ..WriteOptions::default()
    };
    write(&source, options).ok().map(StoredFile::from_bytes)
}

/// Runs the first module and returns the global `out`, and how many modules came from files and
/// were compiled after all.
fn run_modules(mut modules: Modules) -> (String, usize, usize) {
    let mut vm = fresh_vm();
    vm.eval_source("var out = []", &mut DefaultHost)
        .expect("setup");
    let entry = modules.0[0].0.clone();
    let before = vm.stored_counts();
    let result = ModuleRuntime::new().load_and_evaluate_vm_with_host_typed(
        &mut vm,
        None,
        &entry,
        None,
        &mut modules,
    );
    let after = vm.stored_counts();
    if let Err(error) = result {
        let at = error.span;
        vm.eval_source(
            &format!("out.push({:?})", format!("{error} {at:?}")),
            &mut DefaultHost,
        )
        .expect("error");
    }
    let value = vm.eval_source("out.join()", &mut DefaultHost).expect("out");
    let text = text_of(&mut vm, value).expect("text");
    let loaded = after.scripts - before.scripts;
    let compiled = after.compiled - before.compiled;
    (text, loaded as usize, compiled as usize)
}

/// Graphs of modules. The first one is the entry, and all of them tell `out` what happened.
const GRAPHS: &[(&str, &[(&str, &str)])] = &[
    (
        "imports and exports",
        &[
            (
                "main",
                "import d, { a, b as c, inc, 'odd name' as odd } from 'x'; import * as ns from 'x';\
                 import { all, again, renamed } from 'y'; export { a }; export const own = 1;\
                 out.push(d, a, c, odd, typeof ns, Object.keys(ns)); inc(); out.push(a, ns.a, all.a);\
                 const o = { a, d }; const { a: q } = o; out.push(q, o.d, (() => a)(), again, renamed)",
            ),
            (
                "x",
                "export let a = 1; export const b = 'b'; export function inc() { a++; return a }\
                 export default 'default'; let hidden = 5; export { hidden as 'odd name' }",
            ),
            (
                "y",
                "export * from 'x'; export * as all from 'x'; export { b as again } from 'x';\
                 export { default as renamed } from 'x'",
            ),
        ],
    ),
    (
        "cycles",
        &[
            (
                "main",
                "import { odd, table } from 'b'; export function even(n) { return n ? odd(n - 1) : 0 }\
                 out.push(even(4), even(5), table.a)",
            ),
            (
                "b",
                "import { even } from 'main'; export function odd(n) { return n ? even(n - 1) : 1 }\
                 out.push(even(2)); export var table = { a: even.name };",
            ),
        ],
    ),
    (
        "use before the start",
        &[
            (
                "main",
                "import 'b'; export let late = 1; export default class {}",
            ),
            (
                "b",
                "import { late } from 'main'; import D from 'main'; try { late } catch (e) {\
                 out.push(e.name) } try { D } catch (e) { out.push(e.name) }\
                 out.push(typeof (() => late))",
            ),
        ],
    ),
    (
        "constants",
        &[
            (
                "main",
                "import { v } from 'x'; const c = 1; let l = 1; function f() { c = 2 }\
                 for (const g of [f, () => { v = 3 }, () => { c++ }, () => { ({ a: c } = { a: 1 }) },\
                 () => { l = 2 }]) try { g(); out.push('ok') } catch (e) { out.push(e.message) }\
                 out.push(c, l, v)",
            ),
            ("x", "export let v = 'v'"),
        ],
    ),
    (
        "top-level await",
        &[
            (
                "main",
                "import { v } from 'x'; import 'y'; out.push('main ' + v);\
                 for await (const n of [1, Promise.resolve(2)]) out.push(n);\
                 try { await Promise.reject('no') } catch (e) { out.push(e) }",
            ),
            (
                "x",
                "out.push('x'); export const v = await new Promise(r => r('awaited'))",
            ),
            ("y", "out.push('y')"),
        ],
    ),
    (
        "import.meta and default names",
        &[
            (
                "main",
                "import f from 'f'; import C from 'c'; import a from 'a'; const m = import.meta;\
                 out.push(import.meta.url, (() => import.meta === m)(), f.name, new C().k, C.name,\
                 a.name, a.toString(), String(this))",
            ),
            ("f", "export default function() { return import.meta.url }"),
            (
                "c",
                "export default class { k = import.meta.url; static #p = 1 }",
            ),
            ("a", "export default /* é */ (x) => x"),
        ],
    ),
    (
        "names that are bindings and properties",
        &[
            (
                "main",
                "import { a as x } from 'x'; var a = 'own', undefinedLater; let o = { a: 1, x: 2 };\
                 class a2 { a() { return a + this.a.name } } function placeholder() { return x }\
                 out.push(o.a, o.x, x, new a2().a(), placeholder(), typeof missing, typeof a,\
                 [undefinedLater]); { let a = 3; out.push((() => a)()) }",
            ),
            ("x", "export var a = 'x'; a += '!'"),
        ],
    ),
    (
        "errors",
        &[
            (
                "main",
                "import { boom } from 'x';\n\ntry { boom() } catch (e) { out.push(e.stack) }\n  boom()",
            ),
            (
                "x",
                "let o = {};\nexport function boom() {\n return [1].map(() => o.nothing.here()) }",
            ),
        ],
    ),
    (
        "missing export",
        &[
            ("main", "import { nothing } from 'x'"),
            ("x", "export let a"),
        ],
    ),
    (
        "using and nested functions",
        &[(
            "main",
            "{ using r = { [Symbol.dispose]() { out.push('disposed') } }; out.push('used') }\
             export default function named() { return function* () { yield named.name } }\
             out.push(...named()()); if (true) { function inner() { return typeof inner } out.push(inner()) }\
             label: for (var i = 0; ; i++) { for (;;) break label } out.push(i, typeof inner)",
        )],
    ),
];

#[test]
fn stored_modules_give_the_usual_results() {
    for &(name, modules) in GRAPHS {
        let (usual, ..) = run_modules(Modules::new(modules, |_| None));
        let (all, loaded, compiled) =
            run_modules(Modules::new(modules, |text| module_file(text, None)));
        assert_eq!(all, usual, "{name}");
        assert_eq!((loaded, compiled), (modules.len(), 0), "{name}");
        // Without its functions in the file, a linked module is compiled in the middle of a run.
        let nothing = |_: Span| false;
        let roots = |text: &str| module_file(text, Some(&nothing));
        let (part, _, compiled) = run_modules(Modules::new(modules, roots));
        assert_eq!(part, usual, "{name}");
        assert!(compiled <= modules.len(), "{name}");
        // Any module of a graph can be without a file.
        let first = modules[0].1;
        let some = |text: &str| module_file(text, None).filter(|_| text != first);
        assert_eq!(run_modules(Modules::new(modules, some)).0, usual, "{name}");
    }
}

/// Loading a graph can stop between a module and its linking. Its names have to stay then.
#[test]
fn a_module_can_be_linked_long_after_it_was_loaded() {
    let texts = [
        ("main", "import 'x'; import 'gone'"),
        (
            "x",
            "import { w } from 'w'; export let own = 'own ' + w; let hidden = own; \
             out = Object.keys({ own, hidden, w }) + ' ' + hidden",
        ),
        ("w", "export const w = 'w'"),
    ];
    let mut modules = Modules::new(&texts, |text| module_file(text, None));
    let mut vm = fresh_vm();
    vm.pin_bootstrap_atoms();
    vm.eval_source("var out = 'nothing'", &mut DefaultHost)
        .expect("setup");
    let mut runtime = ModuleRuntime::new();
    let mut import = |vm: &mut Vm, url: &str| {
        let result =
            runtime.load_and_evaluate_vm_with_host_typed(vm, None, url, None, &mut modules);
        result.map(|_| ())
    };
    let error = import(&mut vm, "main").expect_err("a module is missing");
    assert_eq!(error.message, "no module gone");
    vm.heap.clear_keep_during_job();
    vm.collect_garbage(&mut DefaultHost);
    vm.reclaim_atoms(0);
    for index in 0..200 {
        vm.intern(&format!("reuses the slots {index}"));
    }
    import(&mut vm, "x").expect("the rest of the graph");
    let value = vm.eval_source("out", &mut DefaultHost).expect("out");
    assert_eq!(text_of(&mut vm, value).expect("text"), "own,hidden,w own w");
}

#[test]
fn a_module_tells_its_imports_and_is_no_script() {
    let text = "import a from 'x'; export * from 'y'; import { b } from 'x'; \
                import j from './j' with { type: 'json', other: 'é' }";
    let file = module_file(text, None).expect("write");
    let vm = fresh_vm();
    // SAFETY: `write` made both files.
    let module = |file| unsafe { StoredModule::new(text, HASH, file) };
    let requests = module(file.clone()).requests().expect("requests");
    let names = requests
        .iter()
        .map(|r| (r.specifier.as_str(), r.mod_type.as_deref()));
    let expected = [("x", None), ("y", None), ("./j", Some("json"))];
    assert_eq!(names.collect::<Vec<_>>(), expected);

    let both = "var a = 1";
    let (script, module) = (stored(both), module_file(both, None).expect("write"));
    let refused = Err(Refused::Source);
    assert_eq!(vm.check_stored(&source(both), &module), refused);
    let as_module = Source {
        module: true,
        ..source(both)
    };
    assert_eq!(vm.check_stored(&as_module, &script), refused);
    assert_eq!(vm.check_stored(&as_module, &module), Ok(()));
    let modules = Modules::new(&[("main", "out.push('compiled')")], |_| {
        Some(script.clone())
    });
    assert_eq!(run_modules(modules).0, "compiled");
}

/// The code of a stub that can still be called, and the script it is in.
fn stored_places(vm: &Vm) -> usize {
    vm.stored.places()
}

fn free_and_reuse(vm: &mut Vm, round: usize) {
    vm.collect_garbage(&mut DefaultHost);
    vm.reclaim_atoms(0);
    for index in 0..100 {
        let text = format!("reuses the slots {round} {index}");
        vm.intern(&text);
        vm.heap.strings.intern_str(&text);
    }
}

/// Collections free the chunks of functions that nobody can call and use their numbers again.
#[test]
fn scripts_come_and_go_without_mixing_up_their_functions() {
    let mut vm = fresh_vm();
    vm.pin_bootstrap_atoms();
    let mut most = 0;
    for round in 0..12 {
        // Another number of functions each time, so that numbers go to other functions.
        let more: String = (0..round % 5)
            .map(|n| format!("function extra{n}() {{ return 'extra' + {n} + round{round} }}\n"))
            .collect();
        let text = format!(
            "{more}var kept{round} = (function() {{ var name{round} = 'n{round}';\n\
             function inner(o) {{ return o.shared + o.own{round} + name{round} }}\n\
             function fails() {{ return null.shared{round} }}\n\
             return {{ inner, fails, dead() {{ return () => o.shared }} }} }})();\n\
             'made {round}'"
        );
        let made = run(&mut vm, stored(&text), &text).expect("script");
        assert_eq!(made, format!("made {round}"));
        free_and_reuse(&mut vm, round);
        for old in round.saturating_sub(2)..=round {
            let call = format!(
                "kept{old}.inner({{ shared: 's', own{old}: 'o' }}) + (() => {{ try {{ kept{old}.fails() }} \
                 catch (e) {{ return e.message }} }})()"
            );
            let value = vm.eval_source(&call, &mut DefaultHost).expect("call");
            let text = text_of(&mut vm, value).expect("text");
            let expected =
                format!("son{old}Cannot read properties of null (reading 'shared{old}')");
            assert_eq!(text, expected, "round {round}");
            free_and_reuse(&mut vm, round);
        }
        if round > 2 {
            let forget = format!(
                "kept{} = null; {}",
                round - 3,
                (0..4)
                    .map(|n| format!("extra{n} = null; "))
                    .collect::<String>()
            );
            vm.eval_source(&forget, &mut DefaultHost).expect("forget");
        }
        free_and_reuse(&mut vm, round);
        most = most.max(stored_places(&vm));
    }
    assert!(most < 8, "{most} scripts are still there");
    let mut names = String::new();
    for round in 0..12 {
        names += &format!("kept{round} = null; ");
    }
    vm.eval_source(&names, &mut DefaultHost)
        .expect("forget all");
    free_and_reuse(&mut vm, 99);
    assert_eq!(stored_places(&vm), 0);
}

/// Both kinds of stubs have a number, but only one of them has an entry in the lazy store.
#[test]
fn freed_stubs_leave_the_deferred_functions_of_others_alone() {
    let mut vm = fresh_vm();
    vm.enable_lazy_compilation_forced();
    let deferred =
        "function a() { return 'a' } function b() { return 'b' } function c() { return 'c' }";
    vm.eval_source(deferred, &mut DefaultHost)
        .expect("deferred");
    let text = "(function(p) { function x() { return p + typeof p } function y() { return [p, x] } \
                function z() { return { p, y } } return 'done' })()";
    assert_eq!(run(&mut vm, stored(text), text).expect("run"), "done");
    let freed = vm.collect_garbage(&mut DefaultHost).chunks_freed;
    assert!(freed >= 3, "{freed} chunks were freed");
    let value = vm.eval_source("a() + b() + c()", &mut DefaultHost);
    assert_eq!(text_of(&mut vm, value.expect("call")).expect("text"), "abc");
}

/// A young collection only looks at new constants, and a stub is older than the code it gets.
#[test]
fn young_collections_keep_the_strings_of_loaded_functions() {
    let text = "function f(o) { return o.x + ' and a string that only this function has' + 12345678901234567890n } \
                'top'";
    let mut vm = fresh_vm();
    run(&mut vm, stored(text), text).expect("top level");
    vm.collect_garbage(&mut DefaultHost);
    for _ in 0..3 {
        let value = vm
            .eval_source("f({ x: 1 })", &mut DefaultHost)
            .expect("call");
        let text = text_of(&mut vm, value).expect("text");
        let expected = "1 and a string that only this function has12345678901234567890";
        assert_eq!(text, expected);
        vm.collect_young(&mut DefaultHost);
        for index in 0..50 {
            vm.heap
                .strings
                .intern_str(&format!("reuses the slots {index}"));
        }
    }
}
