// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for direct JSON data-script evaluation, global binding rules, and bailouts.
//! Every case verifies chunk-count parity to confirm whether the fast path or compiler ran.

use core::fmt::Write;

use super::MIN_DATA_SCRIPT_BYTES;
use crate::Engine;
use crate::error::ErrorKind;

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
    let before = engine.realm().vm.chunks.len();
    assert_eq!(engine.eval_script(&var_src).expect("var"), "undefined");
    assert_eq!(engine.realm().vm.chunks.len(), before);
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
    let before = engine.realm().vm.chunks.len();
    assert_eq!(engine.eval_script(&let_src).expect("let"), "undefined");
    assert_eq!(engine.realm().vm.chunks.len(), before);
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
    let before = engine.realm().vm.chunks.len();
    assert_eq!(engine.eval_script(&const_src).expect("const"), "undefined");
    assert_eq!(engine.realm().vm.chunks.len(), before);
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
    let before = engine.realm().vm.chunks.len();
    let err = engine
        .eval_script(&format!("var taken = {obj};"))
        .expect_err("var collides with let");
    assert_eq!(err.kind, ErrorKind::SyntaxError);
    assert_eq!(engine.realm().vm.chunks.len(), before);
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
    let before = engine.realm().vm.chunks.len();
    assert_eq!(
        engine
            .eval_script(&format!("var watchedVar = {obj};"))
            .expect("var setter"),
        "undefined"
    );
    assert_eq!(engine.realm().vm.chunks.len(), before);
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
    let before = engine.realm().vm.chunks.len();
    assert_eq!(
        engine
            .eval_script(&format!("let shadowed = {obj};"))
            .expect("let shadow"),
        "undefined"
    );
    assert_eq!(engine.realm().vm.chunks.len(), before);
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
    let before = engine.realm().vm.chunks.len();
    assert_eq!(engine.eval_script(&proto_src).expect("proto"), "undefined");
    assert!(engine.realm().vm.chunks.len() > before);
    assert_eq!(
        engine
            .eval_script("Object.getPrototypeOf(withProto) === null")
            .expect("null proto"),
        "true"
    );

    let esc_src = format!("var withEscapedProto = {{\"\\u005f_proto__\":null,{tail};");
    let before = engine.realm().vm.chunks.len();
    assert_eq!(
        engine.eval_script(&esc_src).expect("esc proto"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.len() > before);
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
    let before = engine.realm().vm.chunks.len();
    assert_eq!(
        engine.eval_script(&trailing).expect("trailing comma"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.len() > before);
    assert_eq!(
        engine
            .eval_script("withTrailing.length")
            .expect("trailing len"),
        "100"
    );

    let two_src = format!("var first = {obj}; var second = 42;");
    let before = engine.realm().vm.chunks.len();
    assert_eq!(
        engine.eval_script(&two_src).expect("two stmts"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.len() > before);
    assert_eq!(
        engine
            .eval_script("[first.k0.name, second].join(',')")
            .expect("both"),
        "item_0,42"
    );

    let sep_src = format!("// comment\u{2028}var afterSep = {obj};");
    let before = engine.realm().vm.chunks.len();
    assert_eq!(engine.eval_script(&sep_src).expect("u2028"), "undefined");
    assert!(engine.realm().vm.chunks.len() > before);
    assert_eq!(
        engine.eval_script("afterSep.k0.name").expect("afterSep"),
        "item_0"
    );

    let bad_src = format!("var bad = {{ \"x\": {} }};", "1 + ".repeat(1100));
    let err = engine.eval_script(&bad_src).expect_err("syntax error");
    assert_eq!(err.kind, ErrorKind::SyntaxError);

    let let_name_src = format!("var let = {obj};");
    let before = engine.realm().vm.chunks.len();
    assert_eq!(
        engine.eval_script(&let_name_src).expect("sloppy var let"),
        "undefined"
    );
    assert!(engine.realm().vm.chunks.len() > before);
    assert_eq!(
        engine
            .eval_script("globalThis.let.k0.name")
            .expect("read let"),
        "item_0"
    );
}
