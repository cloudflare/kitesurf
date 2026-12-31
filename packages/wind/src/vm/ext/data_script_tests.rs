// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for direct JSON data-script evaluation, global binding rules, and bailouts.
//! Every case verifies compiled-chunk parity to confirm whether the fast path or compiler ran.

use core::fmt::Write;
use alloc::format;
use alloc::string::{String, ToString};

use super::MIN_DATA_SCRIPT_BYTES;
use crate::Engine;
use crate::error::ErrorKind;
use crate::value::Value;

fn large_json_object() -> String {
    let mut out = String::from("{");
    for i in 0..80 {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "\"k{i}\":{{\"name\":\"item_{i}\",\"ok\":true,\"val\":{i}.5,\"pad\":\"0123456789abcdef\",\"empty\":null}}"
        );
    }
    out.push('}');
    assert!(out.len() >= MIN_DATA_SCRIPT_BYTES);
    out
}

fn large_json_array() -> String {
    let mut out = String::from("[");
    for i in 0..100 {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"id\":{i},\"tag\":\"t{i}\",\"pad\":\"0123456789abcdef0123456789\"}}"
        );
    }
    out.push(']');
    assert!(out.len() >= MIN_DATA_SCRIPT_BYTES);
    out
}

#[test]
fn var_let_and_const_data_scripts_bind_directly_without_compiling_chunks() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(512);
    let obj = large_json_object();
    let arr = large_json_array();

    let var_src = format!("/* header */\n// line comment\nvar dataVar = {obj};\n");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(engine.eval_script(&var_src).expect("var"), "undefined");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(
        engine
            .eval_script(
                "[dataVar.k0.name, dataVar.k79.val, dataVar.k0.ok, dataVar.k0.empty === null,\
                 Object.getOwnPropertyDescriptor(globalThis, 'dataVar').configurable,\
                 Object.getOwnPropertyDescriptor(globalThis, 'dataVar').writable,\
                 Object.getOwnPropertyDescriptor(globalThis, 'dataVar').enumerable].join(',')"
            )
            .expect("var read"),
        "item_0,79.5,true,true,false,true,true"
    );

    let let_src = format!("let dataLet = {arr}");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(engine.eval_script(&let_src).expect("let"), "undefined");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(
        engine
            .eval_script(
                "[dataLet.length, dataLet[0].id, dataLet[99].tag, 'dataLet' in globalThis,\
                 (dataLet = 7, dataLet)].join(',')"
            )
            .expect("let read"),
        "100,0,t99,false,7"
    );

    let const_src = format!("const dataConst = {obj};");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(engine.eval_script(&const_src).expect("const"), "undefined");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(
        engine
            .eval_script("dataConst.k42.name")
            .expect("const read"),
        "item_42"
    );
    let err = engine
        .eval_script("dataConst = 1;")
        .expect_err("const reassign");
    assert_eq!(err.kind, ErrorKind::TypeError);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn global_declaration_conflicts_and_setters_match_js_semantics() {
    let mut engine = Engine::new().expect("engine");
    let obj = large_json_object();
    let arr = large_json_array();

    engine.eval_script("let taken = 1;").expect("prior let");
    let before = engine.realm().vm.chunks.compiled_count();
    let err = engine
        .eval_script(&format!("var taken = {obj};"))
        .expect_err("var collides with let");
    assert_eq!(err.kind, ErrorKind::SyntaxError);
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(engine.eval_script("taken").expect("unchanged"), "1");

    let err = engine
        .eval_script(&format!("let taken = {arr};"))
        .expect_err("let redeclare");
    assert_eq!(err.kind, ErrorKind::SyntaxError);

    engine
        .eval_script(
            "Object.defineProperty(globalThis, 'fixed', { value: 9, configurable: false });",
        )
        .expect("fixed");
    let err = engine
        .eval_script(&format!("const fixed = {obj};"))
        .expect_err("const on non-configurable");
    assert_eq!(err.kind, ErrorKind::SyntaxError);
    assert_eq!(engine.eval_script("fixed").expect("still 9"), "9");

    engine
        .eval_script(
            "var seen = []; Object.defineProperty(globalThis, 'watchedVar', {\
             configurable: true, set(v) { seen.push(v.k0.name); },\
             get() { return 'from-getter'; } });",
        )
        .expect("define var setter");
    // Warm any lazy setter/getter stub before asserting the data-script compiles 0 chunks.
    engine
        .eval_script("watchedVar = { k0: { name: 'warm' } }; watchedVar; seen.length = 0;")
        .expect("warm var setter");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine
            .eval_script(&format!("var watchedVar = {obj};"))
            .expect("var setter"),
        "undefined"
    );
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(
        engine
            .eval_script("[seen.join(','), watchedVar].join('|')")
            .expect("after var setter"),
        "item_0|from-getter"
    );

    engine
        .eval_script(
            "var shadowCalls = 0; Object.defineProperty(globalThis, 'shadowed', {\
             configurable: true, set() { shadowCalls += 1; },\
             get() { return 'global'; } });",
        )
        .expect("define shadowed");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine
            .eval_script(&format!("let shadowed = {obj};"))
            .expect("let shadow"),
        "undefined"
    );
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(
        engine
            .eval_script("[shadowCalls, shadowed.k1.name, globalThis.shadowed].join(',')")
            .expect("shadow check"),
        "0,item_1,global"
    );

    engine
        .eval_script(
            "Object.defineProperty(globalThis, 'ro', { value: 5, writable: false, configurable: false });",
        )
        .expect("ro");
    assert_eq!(
        engine
            .eval_script(&format!("var ro = {obj};"))
            .expect("sloppy ro"),
        "undefined"
    );
    assert_eq!(engine.eval_script("ro").expect("still 5"), "5");
}

#[test]
fn bailouts_fall_back_to_compiler_with_exact_js_semantics() {
    let mut engine = Engine::new().expect("engine");
    let obj = large_json_object();
    let tail = &obj[1..];

    let proto_src = format!("var withProto = {{\"__proto__\":null,{tail};");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(engine.eval_script(&proto_src).expect("proto"), "undefined");
    assert!(engine.realm().vm.chunks.compiled_count() > before);
    assert_eq!(
        engine
            .eval_script("Object.getPrototypeOf(withProto) === null")
            .expect("null proto"),
        "true"
    );

    let esc_src = format!("var withEscapedProto = {{\"\\u005f_proto__\":null,{tail};");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine.eval_script(&esc_src).expect("esc proto"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.compiled_count() > before);
    assert_eq!(
        engine
            .eval_script("Object.getPrototypeOf(withEscapedProto) === null")
            .expect("esc null proto"),
        "true"
    );

    let mut trailing = String::from("var withTrailing = [");
    for i in 0..100 {
        let _ = write!(
            trailing,
            "\"entry_{i:03}_0123456789abcdef0123456789abcdef\","
        );
    }
    trailing.push_str("];");
    assert!(trailing.len() >= MIN_DATA_SCRIPT_BYTES);
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine.eval_script(&trailing).expect("trailing comma"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.compiled_count() > before);
    assert_eq!(
        engine
            .eval_script("withTrailing.length")
            .expect("trailing len"),
        "100"
    );

    let two_src = format!("var first = {obj}; var second = 42;");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine.eval_script(&two_src).expect("two stmts"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.compiled_count() > before);
    assert_eq!(
        engine
            .eval_script("[first.k0.name, second].join(',')")
            .expect("both"),
        "item_0,42"
    );

    let sep_src = format!("// comment\u{2028}var afterSep = {obj};");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(engine.eval_script(&sep_src).expect("u2028"), "undefined");
    assert!(engine.realm().vm.chunks.compiled_count() > before);
    assert_eq!(
        engine.eval_script("afterSep.k0.name").expect("afterSep"),
        "item_0"
    );

    let bad_src = format!("var bad = {{ \"x\": {} }};", "1 + ".repeat(1100));
    let err = engine.eval_script(&bad_src).expect_err("syntax error");
    assert_eq!(err.kind, ErrorKind::SyntaxError);

    let let_name_src = format!("var let = {obj};");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine.eval_script(&let_name_src).expect("sloppy var let"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.compiled_count() > before);
    assert_eq!(
        engine
            .eval_script("globalThis.let.k0.name")
            .expect("read let"),
        "item_0"
    );
}

#[test]
fn member_assignments_return_value_and_respect_lookup_and_receiver() {
    let mut engine = Engine::new().expect("engine");
    let obj = large_json_object();
    let arr = large_json_array();

    let before = engine.realm().vm.chunks.compiled_count();
    let err = engine
        .eval_script(&format!("window.__STATE__ = {obj};"))
        .expect_err("missing window");
    assert_eq!(err.kind, ErrorKind::ReferenceError);
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);

    let before = engine.realm().vm.chunks.compiled_count();
    let ret = engine
        .eval_value(&format!("globalThis.stateA = {arr};"))
        .expect("globalThis assign");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(engine.eval_value("globalThis.stateA").expect("read"), ret);
    assert_eq!(
        engine
            .eval_script("[stateA.length, stateA[0].tag].join(',')")
            .expect("global sync"),
        "100,t0"
    );

    engine
        .eval_script("globalThis.window = globalThis; globalThis.self = globalThis;")
        .expect("aliases");
    let before = engine.realm().vm.chunks.compiled_count();
    let ret = engine
        .eval_value(&format!("window.default = {obj};"))
        .expect("keyword prop");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(engine.eval_value("window.default").expect("default"), ret);
    assert_eq!(
        engine.eval_script("window.default.k0.name").expect("k0"),
        "item_0"
    );

    let before = engine.realm().vm.chunks.compiled_count();
    let ret = engine
        .eval_value(&format!("self.selfState = {arr}"))
        .expect("self assign");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(engine.eval_value("selfState").expect("self sync"), ret);

    let mut engine = Engine::new().expect("proxy engine");
    engine
        .eval_script(
            "var log = []; var target = {}; var proxy = new Proxy(target, {\
             set(t, p, v, r) { log.push('set:' + p + ':' + (r === proxy) + ':' + v.k0.name);\
             t[p] = v; return true; } });\
             Object.defineProperty(globalThis, 'window', { configurable: true,\
             get() { log.push('get:window'); return proxy; } });",
        )
        .expect("proxy setup");
    let bad = format!("window.x = {{ \"a\": {} }};", "1 + ".repeat(1100));
    assert_eq!(
        engine.eval_script(&bad).expect_err("syntax first").kind,
        ErrorKind::SyntaxError
    );
    assert_eq!(engine.eval_script("log.length").expect("no getter"), "0");

    // Warm any lazy getter/trap stub before asserting the data-script compiles 0 chunks.
    engine
        .eval_script(
            "window.__WARM__ = { k0: { name: 'warm' } }; delete target.__WARM__; log.length = 0;",
        )
        .expect("warm proxy set");
    let before = engine.realm().vm.chunks.compiled_count();
    let ret = engine
        .eval_value(&format!("window.__STATE__ = {obj};"))
        .expect("proxy set");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(engine.eval_value("target.__STATE__").expect("stored"), ret);
    assert_eq!(
        engine.eval_script("log.join('|')").expect("order"),
        "get:window|set:__STATE__:true:item_0"
    );

    engine
        .eval_script(
            "var setterLog = []; let self = {};\
             Object.defineProperty(self, 'ro', { value: 7, writable: false });\
             Object.defineProperty(self, 'acc', { set(v) { setterLog.push(v.k1.name); } });",
        )
        .expect("shadowed self");
    let before = engine.realm().vm.chunks.compiled_count();
    let ret = engine
        .eval_value(&format!("self.ro = {obj};"))
        .expect("ro write");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert!(ret.as_object().is_some());
    assert_eq!(engine.eval_script("self.ro").expect("still 7"), "7");

    // Warm any lazy setter stub before asserting the data-script compiles 0 chunks.
    engine
        .eval_script("self.acc = { k1: { name: 'warm' } }; setterLog.length = 0;")
        .expect("warm acc setter");
    let before = engine.realm().vm.chunks.compiled_count();
    let ret = engine
        .eval_value(&format!("self.acc = {obj};"))
        .expect("acc write");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert!(ret.as_object().is_some());
    assert_eq!(
        engine.eval_script("setterLog.join(',')").expect("setter"),
        "item_1"
    );

    engine
        .eval_script("let window = null;")
        .expect("shadow window null");
    let before = engine.realm().vm.chunks.compiled_count();
    let err = engine
        .eval_value(&format!("window.x = {obj};"))
        .expect_err("null base");
    assert_eq!(err.kind, ErrorKind::TypeError);
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
}

#[test]
fn bare_global_assignments_handle_sloppy_let_const_and_tdz() {
    let mut engine = Engine::new().expect("engine");
    let obj = large_json_object();
    let arr = large_json_array();

    let before = engine.realm().vm.chunks.compiled_count();
    let ret = engine
        .eval_value(&format!("freshGlobal = {obj};"))
        .expect("sloppy bare");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(engine.eval_value("globalThis.freshGlobal").expect("g"), ret);
    assert_eq!(
        engine
            .eval_script(
                "[freshGlobal.k0.name,\
                 Object.getOwnPropertyDescriptor(globalThis, 'freshGlobal').configurable]\
                 .join(',')"
            )
            .expect("desc"),
        "item_0,true"
    );

    engine.eval_script("let mutableLet = 1;").expect("let");
    let before = engine.realm().vm.chunks.compiled_count();
    let ret = engine
        .eval_value(&format!("mutableLet = {arr};"))
        .expect("assign let");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(engine.eval_value("mutableLet").expect("updated"), ret);
    assert_eq!(
        engine
            .eval_script("[mutableLet.length, 'mutableLet' in globalThis].join(',')")
            .expect("let check"),
        "100,false"
    );

    engine.eval_script("const lockedConst = 1;").expect("const");
    let before = engine.realm().vm.chunks.compiled_count();
    let err = engine
        .eval_value(&format!("lockedConst = {obj};"))
        .expect_err("assign const");
    assert_eq!(err.kind, ErrorKind::TypeError);
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(engine.eval_script("lockedConst").expect("still 1"), "1");

    assert!(
        engine
            .eval_script("let inTdz = (() => { throw 1; })();")
            .is_err()
    );
    let before = engine.realm().vm.chunks.compiled_count();
    let err = engine
        .eval_value(&format!("inTdz = {obj};"))
        .expect_err("tdz assign");
    assert_eq!(err.kind, ErrorKind::ReferenceError);
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);

    let mid_init = format!("let midInit = ((0, eval)('midInit = {obj};'), 2);");
    let err = engine.eval_script(&mid_init).expect_err("indirect tdz");
    assert_eq!(err.kind, ErrorKind::ReferenceError);
}

#[test]
fn indirect_eval_fast_paths_assignments_and_bails_on_declarations() {
    let mut engine = Engine::new().expect("engine");
    let obj = large_json_object();
    engine
        .eval_script(
            "var window = globalThis;\
             function runEval(s) { return (0, eval)(s); }\
             runEval('1');",
        )
        .expect("setup");

    for (name, text) in [
        ("p1", format!("window.viaEval = {obj};")),
        ("p2", format!("let evalScoped = {obj};")),
        ("p3", format!("var evalVar = {obj};")),
    ] {
        let id = engine.realm_mut().vm.heap.alloc_latin1(text.as_bytes());
        let atom = engine.realm_mut().vm.atoms.intern(name);
        engine
            .realm_mut()
            .vm
            .declare_global(atom, Value::from_string(id), true);
    }

    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine
            .eval_script("runEval(p1) === window.viaEval && window.viaEval.k0.name === 'item_0'")
            .expect("indirect assign"),
        "true"
    );
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before + 1);

    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine
            .eval_script("runEval(p2) === undefined && typeof evalScoped === 'undefined'")
            .expect("indirect let"),
        "true"
    );
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before + 2);

    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine
            .eval_script(
                "runEval(p3) === undefined &&\
                 Object.getOwnPropertyDescriptor(globalThis, 'evalVar').configurable === true"
            )
            .expect("indirect var"),
        "true"
    );
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before + 2);
}

#[test]
fn unicode_escapes_surrogates_u2028_and_proto_values_take_fast_path() {
    let mut engine = Engine::new().expect("engine");
    let obj = large_json_object();
    let tail = &obj[1..];
    let uni_head = concat!(
        "{\"city\":\"Caf\u{00e9} \u{6771}\u{4eac} M\u{00fc}nchen S\u{00e3}o Paulo \u{1f680}\",",
        "\"html\":\"\\u003cscript\\u003e\",",
        "\"rocket\":\"\\uD83D\\uDE80\",",
        "\"loneHi\":\"a\\uD800b\",",
        "\"loneLo\":\"x\\uDFFFy\",",
        "\"\\uD800\":\"loneKeyVal\",",
        "\"lines\":\"a\u{2028}b\u{2029}c\",",
        "\"protoVal\":\"__proto__\",",
        "\"escProtoVal\":\"\\u005f_proto__\","
    );
    let uni_src = format!("var uniData = {uni_head}{tail};");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(engine.eval_script(&uni_src).expect("unicode"), "undefined");
    assert_eq!(engine.realm().vm.chunks.compiled_count(), before);
    assert_eq!(
        engine
            .eval_script(
                "[uniData.city === 'Caf\\u00e9 \\u6771\\u4eac M\\u00fcnchen S\\u00e3o Paulo \\u{1f680}',\
                 uniData.html === '<script>',\
                 uniData.rocket === '\\u{1f680}',\
                 uniData.loneHi.length === 3 && uniData.loneHi.charCodeAt(1) === 0xD800,\
                 uniData.loneLo.length === 3 && uniData.loneLo.charCodeAt(1) === 0xDFFF,\
                 uniData['\\uD800'] === 'loneKeyVal',\
                 uniData.lines.length === 5 && uniData.lines.charCodeAt(1) === 0x2028\
                 && uniData.lines.charCodeAt(3) === 0x2029,\
                 uniData.protoVal === '__proto__' && uniData.escProtoVal === '__proto__']\
                 .every(Boolean)"
            )
            .expect("unicode checks"),
        "true"
    );

    let stand_in_src = format!("var standIn = {{\"pua\":\"x\u{10F000}y\",{tail};");
    let before = engine.realm().vm.chunks.compiled_count();
    assert_eq!(
        engine.eval_script(&stand_in_src).expect("stand-in"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.compiled_count() > before);
    assert_eq!(
        engine
            .eval_script("[standIn.pua.length, standIn.pua.codePointAt(1)].join(',')")
            .expect("pua"),
        "4,1110016"
    );
}

/// Nothing would share the text of a script that leaves no code, so its string keeps its own.
/// The last one looks like data at first, but its method makes it code.
#[test]
fn only_code_shares_the_text_of_its_string() {
    let mut engine = Engine::new().expect("engine");
    let obj = large_json_object();
    let method = obj.replacen("{\"k0\"", "{f() { return 5 },\"k0\"", 1);
    for (text, read, expected, is_shared) in [
        (
            format!("viaData = {obj};"),
            "viaData.k0.name",
            "item_0",
            false,
        ),
        (format!("viaCode = {method};"), "viaCode.f()", "5", true),
    ] {
        let id = engine.realm_mut().vm.heap.alloc_latin1(text.as_bytes());
        let atom = engine.realm_mut().vm.atoms.intern("text");
        let vm = &mut engine.realm_mut().vm;
        vm.declare_global(atom, Value::from_string(id), true);
        engine.eval_script("(0, eval)(text); 0").expect("eval");
        assert_eq!(engine.eval_script(read).expect(read), expected);
        assert_eq!(
            engine.realm().vm.heap.strings.is_shared(id),
            is_shared,
            "{read}"
        );
        assert_eq!(
            engine.eval_script("text.length").expect("length"),
            text.len().to_string()
        );
    }
}
