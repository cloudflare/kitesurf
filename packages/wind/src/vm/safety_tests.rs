// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::panic::{AssertUnwindSafe, catch_unwind};
use alloc::{format, vec};

use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

fn boom(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    panic!("boom");
}

fn survive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let call = || vm.call_value(args[0], Value::UNDEFINED, &[], host);
    let result = catch_unwind(AssertUnwindSafe(call));
    Ok(Value::from_i32(i32::from(result.is_err())))
}

/// `small` runs in the registers that `big` uses for its call. When a panic goes no further than
/// `small`, those of `big` that come after it still have to be there.
#[test]
fn a_caught_panic_leaves_all_callers_their_registers() {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    for (name, function) in [
        ("boom", boom as crate::vm::NativeFnPtr),
        ("survive", survive),
    ] {
        let atom = vm.intern(name);
        let function = vm.register_native(atom, function);
        vm.declare_global(atom, function, true);
    }
    let items = "n,".repeat(40);
    let source = format!(
        "const small = () => survive(() => boom());
         const big = (n) => {{ const caught = small(); return [caught, [{items}].length].join() }}; big(1)"
    );
    let err = engine
        .eval_script(&source)
        .expect_err("panic unwind must poison the VM");
    assert_eq!(err.kind, ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
    assert!(engine.realm().vm.is_poisoned());
    assert!(engine.realm().vm.frames.is_empty());
}

#[test]
fn fused_compare_reloads_after_value_of_allocates() {
    // The gc_zeal build collects before each object, so a shorter loop covers the same path.
    let count = if cfg!(feature = "gc_zeal") { 200 } else { 5000 };
    let source = format!(
        r#"
        var count = 0, o;
        var x = {{ valueOf: function () {{
            for (var i = 0; i < {count}; i++) {{ o = {{ v: i }}; }}
            count++;
            return 10;
        }} }};
        var loops = 0;
        while (x < 5) {{ loops++; }}
        [loops, count, o.v].join();
    "#
    );
    assert_eq!(
        crate::eval_fresh(&source).expect("fused compare"),
        format!("0,1,{}", count - 1)
    );
}

#[test]
fn native_call_reentry_hits_the_depth_limit() {
    let mut engine = crate::Engine::new().expect("engine");
    let source = r#"
        var apply = Function.prototype.apply;
        var list = [apply];
        list.push(list);
        apply.apply(apply, list);
    "#;
    let error = engine
        .eval_script(source)
        .expect_err("unbounded native recursion");
    assert_eq!(error.kind, ErrorKind::RangeError, "{}", error.message);
    assert_eq!(error.message, "Maximum call stack size exceeded");
    assert_eq!(engine.eval_script("1 + 1").expect("recovers"), "2");
}

#[test]
fn huge_array_length_does_not_materialize_dense_elements() {
    let source = r#"
        var a = [];
        a.length = 4294967295;
        [a.length, 0 in a, a[0] === undefined].join();
    "#;
    assert_eq!(
        crate::eval_fresh(source).expect("huge array length"),
        "4294967295,false,true"
    );
}

#[test]
fn sloppy_eval_bindings_survive_collection() {
    let value = crate::eval_fresh("eval('var x = 77'); x").expect("sloppy eval");
    assert_eq!(value, "77");
}

#[test]
fn string_doubling_rejects_rope_overflow() {
    let source = r#"
        var s = "aa";
        for (let i = 0; i < 32; i++) s = s + s;
    "#;
    let error = crate::eval_fresh(source).expect_err("rope overflow");
    assert_eq!(error.kind, ErrorKind::RangeError);
}

#[test]
fn json_scratch_reuse_hides_tail_bytes_after_long_wide_and_range_error() {
    let mut engine = crate::Engine::new().expect("engine");

    let long_ascii = engine
        .eval_script(r#"JSON.stringify({ longKey: "x".repeat(300) })"#)
        .expect("long ascii");
    assert_eq!(
        long_ascii,
        format!(r#"{{"longKey":"{}"}}"#, "x".repeat(300))
    );
    assert!(engine.realm().vm.scratch.json_bytes.len() >= 256);
    assert!(engine.realm().vm.scratch.json_bytes.capacity() <= 4096);

    let short_after_long = engine
        .eval_value(r#"JSON.stringify({ a: 1 })"#)
        .expect("short after long");
    let sid = short_after_long.as_string().expect("short ascii id");
    assert!(engine.realm().vm.heap.strings.is_ascii(sid));
    assert_eq!(
        engine.realm().vm.heap.strings.to_rust_string_lossy(sid),
        r#"{"a":1}"#
    );
    assert!(engine.realm().vm.scratch.json_bytes.len() >= 256);

    let long_latin1 = engine
        .eval_script(r#"JSON.stringify({ k: "\u00e9".repeat(200) })"#)
        .expect("long latin1");
    assert_eq!(
        long_latin1,
        format!(r#"{{"k":"{}"}}"#, "\u{00e9}".repeat(200))
    );
    let short_after_latin1 = engine
        .eval_value(r#"JSON.stringify({ b: 2 })"#)
        .expect("short after latin1");
    let sid = short_after_latin1.as_string().expect("ascii after latin1");
    assert!(engine.realm().vm.heap.strings.is_ascii(sid));
    assert_eq!(
        engine.realm().vm.heap.strings.to_rust_string_lossy(sid),
        r#"{"b":2}"#
    );

    let joined = engine
        .eval_script(r#"JSON.parse('{"s":"a\\nb"}'); ["p", "q", "r"].join("-")"#)
        .expect("parse and join");
    assert_eq!(joined, "p-q-r");
    assert!(engine.realm().vm.scratch.json_bytes.len() >= 256);
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify("hi")"#)
            .expect("after join"),
        r#""hi""#
    );

    let _ = engine
        .eval_script(r#"JSON.stringify("z".repeat(300))"#)
        .expect("re-warm ascii");
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify({ w: "ab\u2603" })"#)
            .expect("wide with ascii prefix"),
        "{\"w\":\"ab\u{2603}\"}"
    );
    let _ = engine
        .eval_script(r#"JSON.stringify("z".repeat(300))"#)
        .expect("re-warm ascii 2");
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify("\u2603")"#)
            .expect("wide without prefix"),
        "\"\u{2603}\""
    );
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify([1, 2])"#)
            .expect("short after wide"),
        "[1,2]"
    );

    let depth_err = engine
        .eval_script(r#"let a = 1; for (let i = 0; i < 520; i++) a = [a]; JSON.stringify(a)"#)
        .expect_err("depth limit RangeError");
    assert_eq!(depth_err.kind, ErrorKind::RangeError);
    assert!(engine.realm().vm.scratch.json_bytes.len() >= 512);
    assert!(engine.realm().vm.scratch.json_bytes.capacity() <= 4096);
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify({ ok: 1 })"#)
            .expect("short after depth RangeError"),
        r#"{"ok":1}"#
    );
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify("\u2603")"#)
            .expect("wide after depth RangeError"),
        "\"\u{2603}\""
    );

    let to_json_err = engine
        .eval_script(
            r#"JSON.stringify({ a: "y".repeat(300), b: { toJSON() { throw new RangeError("boom"); } } })"#,
        )
        .expect_err("toJSON RangeError");
    assert_eq!(to_json_err.kind, ErrorKind::RangeError);
    assert_eq!(
        engine
            .eval_script(r#"JSON.stringify({ ok: 2 })"#)
            .expect("short after toJSON RangeError"),
        r#"{"ok":2}"#
    );

    engine
        .realm_mut()
        .vm
        .scratch
        .put_json_bytes(vec![b'Q'; 4097]);
    assert!(engine.realm().vm.scratch.json_bytes.capacity() <= 4096);
}
