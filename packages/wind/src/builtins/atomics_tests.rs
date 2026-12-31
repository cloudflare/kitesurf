// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::ErrorKind;

fn eval(source: &str) -> String {
    crate::eval_fresh_with_options(source, crate::RealmOptions::with_proposals())
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn failure(source: &str) -> ErrorKind {
    match crate::eval_fresh_with_options(source, crate::RealmOptions::with_proposals()) {
        Ok(value) => panic!("{source}: expected error, got {value}"),
        Err(error) => error.kind,
    }
}

fn assert_failure(sources: &[&str], kind: ErrorKind) {
    for source in sources {
        assert_eq!(failure(source), kind, "{source}");
    }
}

#[test]
fn atomics_object_shape_and_descriptors() {
    assert_eq!(eval("typeof Atomics"), "object");
    let tag_checks = r#"
        var tag = Object.getOwnPropertyDescriptor(Atomics, Symbol.toStringTag);
        var global = Object.getOwnPropertyDescriptor(globalThis, "Atomics");
        var load = Object.getOwnPropertyDescriptor(Atomics, "load");
        [(Object.getPrototypeOf(Atomics) === Object.prototype), tag.value, tag.writable,
         tag.enumerable, tag.configurable, global.writable, global.enumerable,
         global.configurable, load.enumerable, load.writable, load.configurable].join(",");
    "#;
    assert_eq!(
        eval(tag_checks),
        "true,Atomics,false,false,true,true,false,true,false,true,true"
    );
    let names = "[Atomics.add.length, Atomics.compareExchange.length, Atomics.load.length, \
                 Atomics.isLockFree.length, Atomics.notify.length, Atomics.wait.length, \
                 Atomics.waitAsync.length, Atomics.pause.length].join(':');";
    assert_eq!(eval(names), "3:4:2:1:3:4:4:0");
    assert_eq!(eval("Atomics.load.name + Atomics.pause.name"), "loadpause");
    assert_failure(&["Atomics()", "new Atomics()"], ErrorKind::TypeError);
    assert_eq!(eval("typeof Atomics.pause()"), "undefined");
    assert_eq!(
        eval("typeof Atomics.pause(3) === typeof Atomics.pause(NaN)"),
        "true"
    );
    assert_failure(&["Atomics.pause(Symbol())"], ErrorKind::TypeError);
    assert_failure(
        &["Atomics.pause(-1)", "Atomics.pause(Infinity)"],
        ErrorKind::RangeError,
    );
}

#[test]
fn atomics_load_and_store_across_integer_views() {
    let src = r#"
        var a = new Int32Array(new SharedArrayBuffer(16));
        var loaded = [Atomics.store(a, 0, 42), Atomics.load(a, 0), a[0]].join(",");
        Atomics.store(a, 1, 0x7fffffff); var wrapped = [Atomics.add(a, 1, 1), Atomics.load(a, 1)].join(",");
        var b = new Uint8Array(new ArrayBuffer(4)); var closed = [Atomics.store(b, 0, 300), Atomics.load(b, 0)].join(",");
        var c = new Int8Array(new SharedArrayBuffer(4)); var signed = [Atomics.store(c, 0, -1), Atomics.load(c, 0)].join(",");
        var d = new Uint16Array(new SharedArrayBuffer(4)); var sixteen = [Atomics.store(d, 0, -2), Atomics.load(d, 0)].join(",");
        [loaded, wrapped, closed, signed, sixteen].join("|");
    "#;
    assert_eq!(
        eval(src),
        "42,42,42|2147483647,-2147483648|300,44|-1,-1|-2,65534"
    );
    let src = r#"
        var a = new Int32Array(new SharedArrayBuffer(8)); [Object.is(Atomics.store(a, 0, -0), 0),
         a[0], Atomics.store(a, 1, 3.9), a[1], Atomics.store(a, 0, undefined), a[0]].join(",");
    "#;
    assert_eq!(eval(src), "true,0,3,3,0,0");
}

#[test]
fn atomics_bitwise_rmw_exchange_and_compare_exchange() {
    let src = r#"
        var a = new Int32Array(new SharedArrayBuffer(8));
        Atomics.store(a, 0, 0x33333333); var and = [Atomics.and(a, 0, 0x55555555), a[0]].join(",");
        Atomics.store(a, 0, 0x33333333); var xor = [Atomics.xor(a, 0, 0x55555555), a[0] === (0x33333333 ^ 0x55555555)].join(",");
        Atomics.store(a, 0, 10); var sub = [Atomics.sub(a, 0, 3), a[0]].join(",");
        var exchange = [Atomics.exchange(a, 0, 99), a[0]].join(",");
        var b = new Uint8Array(new SharedArrayBuffer(2)); Atomics.store(b, 0, 0x0f);
        var or = [Atomics.or(b, 0, 0x30), b[0]].join(",");
        [and, xor, sub, exchange, or].join("|");
    "#;
    assert_eq!(
        eval(src),
        "858993459,286331153|858993459,true|10,7|7,99|15,63"
    );
    let src = r#"
        var a = new Int32Array(new SharedArrayBuffer(8)); Atomics.store(a, 0, 7);
        var hit = [Atomics.compareExchange(a, 0, 7, 11), Atomics.load(a, 0)].join(",");
        Atomics.store(a, 0, 7); var miss = [Atomics.compareExchange(a, 0, 8, 11), Atomics.load(a, 0)].join(",");
        [hit, miss].join("|");
    "#;
    assert_eq!(eval(src), "7,11|7,7");
}

#[test]
fn atomics_bigint64_and_biguint64_views() {
    let src = r#"
        var a = new BigInt64Array(new SharedArrayBuffer(16));
        [String(Atomics.store(a, 0, 5n)), String(Atomics.add(a, 0, 10n)), String(Atomics.load(a, 0)),
         String(Atomics.sub(a, 0, 3n)), String(Atomics.and(a, 0, 0xfn)), String(Atomics.load(a, 0))].join(",");
    "#;
    assert_eq!(eval(src), "5,5,15,15,12,12");
    let src = r#"
        var a = new BigUint64Array(new SharedArrayBuffer(16)); String(Atomics.store(a, 0, -1n));
        [String(Atomics.load(a, 0)), String(Atomics.compareExchange(a, 0, -1n, 42n)),
         String(Atomics.load(a, 0)), String(Atomics.exchange(a, 0, 7n)), String(Atomics.load(a, 0))].join(",");
    "#;
    assert_eq!(
        eval(src),
        "18446744073709551615,18446744073709551615,42,42,7"
    );
    let src = r#"
        var a = new BigInt64Array(new SharedArrayBuffer(16));
        var object = { valueOf: function() { return 7n; } };
        var primitive = { [Symbol.toPrimitive]: function() { return 9n; } };
        [String(Atomics.store(a, 0, object)), String(Atomics.store(a, 1, primitive)),
         String(Atomics.load(a, 0)), String(Atomics.load(a, 1)), String(Atomics.store(a, 0, "3"))].join(",");
    "#;
    assert_eq!(eval(src), "7,9,7,9,3");
}

#[test]
fn atomics_validation_rejects_bad_views_and_indices() {
    assert_failure(
        &[
            "Atomics.load(new Float32Array(new SharedArrayBuffer(4)), 0)",
            "Atomics.store(new Float64Array(new SharedArrayBuffer(8)), 0, 1)",
            "Atomics.add(new Uint8ClampedArray(new SharedArrayBuffer(4)), 0, 1)",
            "Atomics.load(new DataView(new ArrayBuffer(4)), 0)",
            "Atomics.load({}, 0)",
            "var b = new ArrayBuffer(4); var a = new Int32Array(b); b.transfer(); Atomics.load(a, 0)",
            "var a = new Float32Array(new SharedArrayBuffer(4)); \
             var i = { valueOf: function() { throw new Error('coerced'); } }; Atomics.load(a, i)",
            "var a = new BigInt64Array(new SharedArrayBuffer(8)); Atomics.store(a, 0, 1)",
            "var a = new Int32Array(new SharedArrayBuffer(8)); Atomics.store(a, 0, Symbol())",
        ],
        ErrorKind::TypeError,
    );
    assert_failure(
        &[
            "Atomics.load(new Int32Array(new SharedArrayBuffer(8)), 2)",
            "Atomics.load(new Int32Array(new SharedArrayBuffer(8)), -1)",
            "Atomics.load(new Int32Array(new SharedArrayBuffer(8)), Infinity)",
            "Atomics.load(new Int32Array(new SharedArrayBuffer(0)), NaN)",
        ],
        ErrorKind::RangeError,
    );
}

#[test]
fn atomics_is_lock_free_reports_supported_sizes() {
    let src = "[1, 2, 4, 8].map(function(n) { return Atomics.isLockFree(n); }).join(',')";
    assert_eq!(eval(src), "true,true,true,true");
    let cases = "[Atomics.isLockFree(0), Atomics.isLockFree(3), Atomics.isLockFree(3.14), \
                 Atomics.isLockFree('2'), Atomics.isLockFree(true), \
                 Atomics.isLockFree(NaN), Atomics.isLockFree(Infinity)].join(',')";
    assert_eq!(eval(cases), "false,false,false,true,true,false,false");
}

#[test]
fn atomics_wait_wait_async_and_notify() {
    let src = r#"
        var a = new Int32Array(new SharedArrayBuffer(8)); Atomics.store(a, 0, 5);
        var equal = Atomics.wait(a, 0, 5, 0); var different = Atomics.wait(a, 0, 4, 0);
        var b = new BigInt64Array(new SharedArrayBuffer(8)); var bigEqual = Atomics.wait(b, 0, 0n, 0);
        Atomics.store(b, 0, 1n); var bigDifferent = Atomics.wait(b, 0, 0n, 0);
        [equal, different, bigEqual, bigDifferent].join(",");
    "#;
    assert_eq!(eval(src), "timed-out,not-equal,timed-out,not-equal");
    assert_failure(
        &[
            "Atomics.wait(new Int32Array(new ArrayBuffer(8)), 0, 0, 0)",
            "Atomics.wait(new Int16Array(new SharedArrayBuffer(8)), 0, 0, 0)",
            "Atomics.wait(new BigUint64Array(new SharedArrayBuffer(8)), 0, 0, 0)",
            "Atomics.waitAsync(new Int32Array(new ArrayBuffer(8)), 0, 0)",
            "Atomics.notify(new Int16Array(new SharedArrayBuffer(8)), 0, 0)",
            "Atomics.notify(new Int32Array(new SharedArrayBuffer(8)), 0, Symbol())",
        ],
        ErrorKind::TypeError,
    );
    let async_src = r#"
        var a = new Int32Array(new SharedArrayBuffer(8)); var one = Atomics.waitAsync(a, 0, 1);
        var two = Atomics.waitAsync(a, 0, 0, 0); var b = new BigInt64Array(new SharedArrayBuffer(8));
        var three = Atomics.waitAsync(b, 0, 1n);
        [one.async, one.value, Object.keys(one).join("+"), two.async, two.value, three.value].join(",");
    "#;
    assert_eq!(
        eval(async_src),
        "false,not-equal,async+value,false,timed-out,not-equal"
    );
    let notify_src = r#"
        var a = new Int32Array(new SharedArrayBuffer(8)); var b = new Int32Array(new ArrayBuffer(8));
        [Atomics.notify(a, 0), Atomics.notify(a, 0, 1), Atomics.notify(a, 0, undefined), Atomics.notify(b, 0, 0)].join(",");
    "#;
    assert_eq!(eval(notify_src), "0,0,0,0");
    let gsab = r#"
        var gsab = new SharedArrayBuffer(0, { maxByteLength: 4 }); var ta = new Int32Array(gsab);
        var index = { valueOf: function() { gsab.grow(4); return 0; } };
        Atomics.wait(ta, index, 0, 0);
    "#;
    let bad_index = "var a = new Int32Array(new SharedArrayBuffer(8)); \
                     Atomics.wait(a, { valueOf: function() { throw new RangeError('x'); } }, 0, 0)";
    assert_failure(
        &[
            "Atomics.notify(new Int32Array(new SharedArrayBuffer(8)), 2, 0)",
            gsab,
            bad_index,
        ],
        ErrorKind::RangeError,
    );
}

#[test]
fn atomics_wait_async_promises_and_notify_counts() {
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"
        var i32a = new Int32Array(new SharedArrayBuffer(8));
        var big = new BigInt64Array(new SharedArrayBuffer(8));
        var outcomes = [];
        var first = Atomics.waitAsync(i32a, 0, 0);
        var second = Atomics.waitAsync(i32a, 0, 0);
        first.value.then(function(value) { outcomes.push("i32:" + value); });
        second.value.then(function(value) { outcomes.push("i32b:" + value); });
        var bigWait = Atomics.waitAsync(big, 0, 0n);
        bigWait.value.then(function(value) { outcomes.push("big:" + value); });
        [first.async, second.async, bigWait.async].join(",");
    "#;
    assert_eq!(engine.eval_script(setup).expect("setup"), "true,true,true");
    assert_eq!(
        engine
            .eval_script("Atomics.notify(i32a, 0, 1)")
            .expect("one"),
        "1"
    );
    assert_eq!(
        engine.eval_script("Atomics.notify(i32a, 0)").expect("rest"),
        "1"
    );
    assert_eq!(
        engine.eval_script("Atomics.notify(big, 0)").expect("big"),
        "1"
    );
    assert_eq!(
        engine
            .eval_script("outcomes.sort().join(',')")
            .expect("outcomes"),
        "big:ok,i32:ok,i32b:ok"
    );
    engine
        .eval_script(
            "var timed = null; \
             Atomics.waitAsync(i32a, 0, 0, 10).value.then(function(value) { timed = value; });",
        )
        .expect("timer");
    assert_eq!(engine.eval_script("timed").expect("timed"), "timed-out");
}

#[test]
fn the_first_wait_async_uses_the_microtask_of_the_fresh_realm() {
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"
        var outcome = 'pending';
        var a = new Int32Array(new SharedArrayBuffer(8));
        globalThis.queueMicrotask = function () { throw new Error('page microtask'); };
        Atomics.waitAsync(a, 0, 0, 1).value.then(function (value) { outcome = value; });
    "#;
    engine.eval_script(setup).expect("setup");
    assert_eq!(engine.eval_script("outcome").expect("outcome"), "timed-out");
}

#[test]
fn atomics_write_methods_reject_immutable_buffers() {
    let make = "var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());";
    let writes = [
        "Atomics.store(a,0,1)",
        "Atomics.add(a,0,1)",
        "Atomics.sub(a,0,1)",
        "Atomics.and(a,0,1)",
        "Atomics.or(a,0,1)",
        "Atomics.xor(a,0,1)",
        "Atomics.exchange(a,0,1)",
        "Atomics.compareExchange(a,0,0,1)",
    ];
    let mut sources = Vec::new();
    for call in writes {
        sources.push(format!("{make}{call}"));
    }
    let coercion = [
        "var calls=[];var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());\
         try{Atomics.add(a,{valueOf(){calls.push('i');return 0}},\
         {valueOf(){calls.push('v');return 1}})}catch(e){calls.push(e.constructor.name)}\
         calls.join(',')",
        "var calls=[];var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());\
         try{Atomics.compareExchange(a,{valueOf(){calls.push('i');return 0}},\
         {valueOf(){calls.push('e');return 0}},\
         {valueOf(){calls.push('r');return 1}})}catch(e){calls.push(e.constructor.name)}\
         calls.join(',')",
        "var calls=[];var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());\
         try{Atomics.store(a,{valueOf(){calls.push('i');return 0}},\
         {valueOf(){calls.push('v');return 1}})}catch(e){calls.push(e.constructor.name)}\
         calls.join(',')",
        "var b=(new ArrayBuffer(8)).transferToImmutable();var a=new Int32Array(b);\
         try{Atomics.store(a,0,1);'no'}catch(e){e.constructor.name}",
    ];
    for src in &coercion {
        assert_eq!(eval(src), "TypeError", "{src}");
    }
    for src in &sources {
        assert_eq!(failure(src), ErrorKind::TypeError, "{src}");
    }
    assert_eq!(
        eval("var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());Atomics.load(a,0)"),
        "0"
    );
    assert_eq!(
        eval(
            "var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());Atomics.notify(a,0)"
        ),
        "0"
    );
    assert_eq!(
        eval(
            "var calls=[];var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());\
              Atomics.notify(a,{valueOf(){calls.push('i');return 0}},\
              {valueOf(){calls.push('c');return 1}});calls.join(',')"
        ),
        "i,c"
    );
    assert_eq!(
        eval("var a=new Int32Array(new ArrayBuffer(8));Atomics.store(a,0,5)"),
        "5"
    );
    assert_eq!(
        eval("var a=new Int32Array(new SharedArrayBuffer(8));Atomics.add(a,0,2)"),
        "0"
    );
}
