// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;
use std::collections::HashMap;
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::*;
use crate::builtins::typed_array::external::{
    alloc_external_buffer, shared_array_buffer_proto, typed_array_proto_for_kind,
};
use crate::builtins::typed_array::view::alloc_view;
use crate::builtins::typed_array_ops::TypedArrayKind as Kind;
use crate::error::ErrorKind;
use crate::host::{BufferViewSpec, HostHandle, HostHooks};
use crate::realm::Realm;
use crate::value::Value;

struct TestHost {
    buffers: RefCell<HashMap<u32, Vec<u8>>>,
    detached: RefCell<HashMap<u32, bool>>,
    return_none: bool,
    ops: RefCell<Vec<(Option<BufferViewSpec>, String)>>,
    reads: RefCell<u32>,
    writes: RefCell<u32>,
}

impl TestHost {
    fn new(return_none: bool) -> Self {
        Self {
            buffers: RefCell::new(HashMap::new()),
            detached: RefCell::new(HashMap::new()),
            return_none,
            ops: RefCell::new(Vec::new()),
            reads: RefCell::new(0),
            writes: RefCell::new(0),
        }
    }

    fn set_bytes(&self, raw: u32, bytes: Vec<u8>) {
        self.buffers.borrow_mut().insert(raw, bytes);
    }
}

impl HostHooks<Vm> for TestHost {
    fn host_buffer_len(&mut self, _vm: &mut Vm, h: HostHandle) -> Option<(u32, bool)> {
        let raw = h.raw();
        let detached = self.detached.borrow().get(&raw).copied().unwrap_or(false);
        let len = self
            .buffers
            .borrow()
            .get(&raw)
            .map_or(0, |bytes| bytes.len()) as u32;
        Some((len, detached))
    }

    fn host_buffer_read(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        offset: u32,
        out: &mut [u8],
    ) -> bool {
        *self.reads.borrow_mut() += 1;
        let buffers = self.buffers.borrow();
        let Some(bytes) = buffers.get(&h.raw()) else {
            return false;
        };
        let start = offset as usize;
        let Some(slice) = bytes.get(start..start + out.len()) else {
            return false;
        };
        out.copy_from_slice(slice);
        true
    }

    fn host_buffer_write(&mut self, _vm: &mut Vm, h: HostHandle, offset: u32, src: &[u8]) -> bool {
        *self.writes.borrow_mut() += 1;
        let mut buffers = self.buffers.borrow_mut();
        let Some(bytes) = buffers.get_mut(&h.raw()) else {
            return false;
        };
        let start = offset as usize;
        let Some(dst) = bytes.get_mut(start..start + src.len()) else {
            return false;
        };
        dst.copy_from_slice(src);
        true
    }

    fn host_buffer_op(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        view: Option<BufferViewSpec>,
        method: &str,
        _args: &[Value],
    ) -> Option<Result<Value, crate::error::JsError>> {
        if self.return_none {
            return None;
        }
        self.ops.borrow_mut().push((view, method.to_owned()));
        if matches!(
            method,
            "transfer" | "transferToFixedLength" | "transferToImmutable"
        ) {
            self.buffers
                .borrow_mut()
                .entry(h.raw())
                .or_default()
                .clear();
            self.detached.borrow_mut().insert(h.raw(), true);
        }
        Some(Ok(Value::from_i32(42)))
    }
}

fn keep(vm: &mut Vm, id: ObjectId) -> ObjectId {
    vm.heap.roots.push(Value::from_object(id));
    id
}

fn bind_global(realm: &mut Realm, name: &str, value: Value) {
    let atom = realm.vm.intern(name);
    realm.vm.declare_global(atom, value, true);
}

fn eval_text(realm: &mut Realm, host: &mut TestHost, src: &str) -> String {
    let value = realm
        .eval_value(src, host)
        .unwrap_or_else(|error| panic!("{src}: {error}"));
    if let Some(int) = value.as_i32() {
        return int.to_string();
    }
    if value.is_f64() {
        return crate::builtins::number_ops::number_to_string(value.as_f64_unchecked(), 10);
    }
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, host, value)
        .unwrap_or_else(|error| panic!("{src}: {error}"));
    let Some(id) = text.as_string() else {
        return String::new();
    };
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

fn realm_with_proposals() -> Realm {
    Realm::with_proposals().expect("realm")
}

fn external_ab(realm: &mut Realm, handle: u32, len: u32, shared: bool) -> ObjectId {
    let proto = if shared {
        let mut host = TestHost::new(true);
        shared_array_buffer_proto(&mut realm.vm, &mut host)
    } else {
        realm.vm.intrinsics.array_buffer_proto
    };
    let id = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(handle),
        len,
        len,
        false,
        shared,
        false,
        proto,
    );
    keep(&mut realm.vm, id)
}

#[test]
fn external_slice_functions_copy_host_bytes_without_panics() {
    let mut realm = realm_with_proposals();
    let mut host = TestHost::new(true);
    host.set_bytes(1, vec![1, 2, 3, 4]);
    let ab = external_ab(&mut realm, 1, 4, false);
    bind_global(&mut realm, "extBuf", Value::from_object(ab));
    let slice = "new Uint8Array(extBuf.slice(1,3)).join()";
    assert_eq!(eval_text(&mut realm, &mut host, slice), "2,3");
    let immutable = "new Uint8Array(extBuf.sliceToImmutable(1,3)).join()";
    assert_eq!(eval_text(&mut realm, &mut host, immutable), "2,3");
    assert_eq!(host.buffers.borrow()[&1], vec![1, 2, 3, 4]);
    assert_eq!(eval_text(&mut realm, &mut host, "extBuf.detached"), "false");
    assert!(*host.reads.borrow() > 0);

    host.set_bytes(2, vec![1, 2, 3, 4]);
    let sab = external_ab(&mut realm, 2, 4, true);
    bind_global(&mut realm, "extSab", Value::from_object(sab));
    let sab_slice = "new Uint8Array(extSab.slice(1,3)).join()";
    assert_eq!(eval_text(&mut realm, &mut host, sab_slice), "2,3");
    assert_eq!(host.buffers.borrow()[&2], vec![1, 2, 3, 4]);

    host.return_none = false;
    assert_eq!(eval_text(&mut realm, &mut host, "extBuf.slice(0,1)"), "42");
    let immutable = "extBuf.sliceToImmutable(0,1)";
    assert_eq!(eval_text(&mut realm, &mut host, immutable), "42");
    let methods: Vec<String> = host
        .ops
        .borrow()
        .iter()
        .map(|(_, method)| method.clone())
        .collect();
    assert!(methods.iter().any(|method| method == "slice"));
    assert!(methods.iter().any(|method| method == "sliceToImmutable"));
}

#[test]
fn external_species_results_receive_copied_bytes() {
    let mut realm = realm_with_proposals();
    let mut host = TestHost::new(true);
    host.set_bytes(3, vec![9, 9, 9, 9]);
    let dest = external_ab(&mut realm, 3, 4, false);
    bind_global(&mut realm, "extDest", Value::from_object(dest));
    let src = r#"
        var src=new ArrayBuffer(4);
        new Uint8Array(src).set([5,6,7,8]);
        src.constructor={[Symbol.species]:function(){return extDest;}};
        src.slice(1,3);
        new Uint8Array(extDest).join();
    "#;
    assert_eq!(eval_text(&mut realm, &mut host, src), "6,7,9,9");
    assert_eq!(host.buffers.borrow()[&3], vec![6, 7, 9, 9]);

    host.set_bytes(4, vec![9, 9, 9, 9]);
    let sab_dest = external_ab(&mut realm, 4, 4, true);
    bind_global(&mut realm, "extSabDest", Value::from_object(sab_dest));
    let sab_src = r#"
        var src=new SharedArrayBuffer(4);
        new Uint8Array(src).set([5,6,7,8]);
        src.constructor={[Symbol.species]:function(){return extSabDest;}};
        src.slice(1,3);
        new Uint8Array(extSabDest).join();
    "#;
    assert_eq!(eval_text(&mut realm, &mut host, sab_src), "6,7,9,9");
    assert_eq!(host.buffers.borrow()[&4], vec![6, 7, 9, 9]);
}

#[test]
fn external_transfers_detach_host_or_throw_and_leave_source() {
    for method in ["transfer", "transferToFixedLength", "transferToImmutable"] {
        let mut realm = realm_with_proposals();
        let mut host = TestHost::new(true);
        host.set_bytes(1, vec![1, 2, 3, 4]);
        let ab = external_ab(&mut realm, 1, 4, false);
        bind_global(&mut realm, "extBuf", Value::from_object(ab));
        let src = format!("extBuf.{method}()");
        let error = realm
            .eval_value(&src, &mut host)
            .expect_err("host cannot transfer");
        assert_eq!(error.kind, ErrorKind::TypeError, "{method}");
        assert_eq!(host.buffers.borrow()[&1], vec![1, 2, 3, 4], "{method}");
        assert!(
            !host.detached.borrow().get(&1).copied().unwrap_or(false),
            "{method}"
        );
        assert_eq!(eval_text(&mut realm, &mut host, "extBuf.detached"), "false");
        assert_eq!(eval_text(&mut realm, &mut host, "extBuf.byteLength"), "4");
    }
    for method in ["transfer", "transferToFixedLength", "transferToImmutable"] {
        let mut realm = realm_with_proposals();
        let mut host = TestHost::new(false);
        host.set_bytes(1, vec![1, 2, 3, 4]);
        let ab = external_ab(&mut realm, 1, 4, false);
        bind_global(&mut realm, "extBuf", Value::from_object(ab));
        let src = format!("extBuf.{method}()");
        assert_eq!(eval_text(&mut realm, &mut host, &src), "42");
        assert_eq!(eval_text(&mut realm, &mut host, "extBuf.detached"), "true");
        assert!(
            host.ops.borrow().iter().any(|(_, called)| called == method),
            "{method}"
        );
    }
}

#[test]
fn external_store_current_writes_host_bytes_for_set_and_comparator_sort() {
    let mut realm = realm_with_proposals();
    let mut host = TestHost::new(true);
    host.set_bytes(1, vec![3, 1, 4, 2]);
    let ab = external_ab(&mut realm, 1, 4, false);
    let proto = typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint8);
    let view = alloc_view(&mut realm.vm, ab, 0, 4, Kind::Uint8.code(), proto);
    keep(&mut realm.vm, view);
    bind_global(&mut realm, "ext", Value::from_object(view));
    let set = "ext.set({0:9,length:1}); ext.join()";
    assert_eq!(eval_text(&mut realm, &mut host, set), "9,1,4,2");
    assert_eq!(host.buffers.borrow()[&1], vec![9, 1, 4, 2]);
    let sort = "ext.sort(function(a,b){return a-b}); ext.join()";
    assert_eq!(eval_text(&mut realm, &mut host, sort), "1,2,4,9");
    assert_eq!(host.buffers.borrow()[&1], vec![1, 2, 4, 9]);
    assert!(*host.writes.borrow() > 0);
}

#[test]
fn copying_typed_array_methods_work_on_offset_views() {
    let src = r#"
        var ab=new ArrayBuffer(16);
        var all=new Uint8Array(ab);
        all.set([9,1,2,3,8,7,6,5,4,3,2,1,7,7,7,7]);
        var v=new Uint8Array(ab,2,4);
        var r=v.toReversed();
        var w=v.with(1,42);
        var w2=v.with(-1,42);
        var s=v.toSorted();
        var sc=v.toSorted(function(a,b){return b-a;});
        [r.join(','),w.join(','),w2.join(','),s.join(','),sc.join(','),
         v.join(','),all.join(',')].join('|');
    "#;
    let expected = "7,8,3,2|2,42,8,7|2,3,8,42|2,3,7,8|8,7,3,2|2,3,8,7|\
                    9,1,2,3,8,7,6,5,4,3,2,1,7,7,7,7";
    assert_eq!(
        crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
            .expect("copying methods"),
        expected
    );
}

#[test]
fn numeric_sort_covers_all_types_on_shared_views_with_guards() {
    let src = r#"
        var guard = 5;
        var guardCount = 5;
        var kinds = ['Int8Array','Uint8Array','Uint8ClampedArray','Int16Array',
                     'Uint16Array','Int32Array','Uint32Array','Float32Array',
                     'Float64Array','Float16Array','BigInt64Array','BigUint64Array'];
        var failures = [];
        function guardBytesOk(u8, total) {
            for (var i = 0; i < guard; i++) { if (u8[i] !== 77) return false; }
            for (var j = total - guard; j < total; j++) { if (u8[j] !== 77) return false; }
            return true;
        }
        for (var k = 0; k < kinds.length; k++) {
            var name = kinds[k];
            var Ctor = globalThis[name];
            var size = Ctor.BYTES_PER_ELEMENT;
            guard = guardCount * size;
            var isFloat = name === 'Float32Array' || name === 'Float64Array' ||
                          name === 'Float16Array';
            var isBig = name.indexOf('Big') === 0;
            var input;
            if (isFloat) input = [NaN, 1.5, -0, 0, -2, NaN, 1.5];
            else if (isBig) input = [3n, -5n, 3n, 0n, -5n];
            else input = [Ctor === Int8Array ? -128 : 3, 0, 127, 0, 3];
            var total = guard * 2 + input.length * size;
            var sab = new SharedArrayBuffer(total);
            var u8 = new Uint8Array(sab);
            u8.fill(77);
            var view = new Ctor(sab, guard, input.length);
            for (var i = 0; i < input.length; i++) view[i] = input[i];
            var expected = Array.from(view);
            view.sort();
            if (!guardBytesOk(u8, total)) failures.push(name + ':guard');
            if (isFloat) {
                if (view[0] !== -2 || !Object.is(view[1], -0) ||
                    !Object.is(view[2], 0) || view[3] !== 1.5 ||
                    view[4] !== 1.5 || !Number.isNaN(view[5]) ||
                    !Number.isNaN(view[6])) {
                    failures.push(name + ':values');
                }
            } else {
                expected.sort(function(a, b) {
                    return a < b ? -1 : a > b ? 1 : 0;
                });
                for (var j = 0; j < expected.length; j++) {
                    if (view[j] !== expected[j]) {
                        failures.push(name + ':values');
                        break;
                    }
                }
            }
            var emptySab = new SharedArrayBuffer(guard * 2);
            var emptyBytes = new Uint8Array(emptySab);
            emptyBytes.fill(77);
            new Ctor(emptySab, guard, 0).sort();
            if (!guardBytesOk(emptyBytes, guard * 2)) {
                failures.push(name + ':empty');
            }
            var oneSab = new SharedArrayBuffer(guard * 2 + size);
            var oneBytes = new Uint8Array(oneSab);
            oneBytes.fill(77);
            var one = new Ctor(oneSab, guard, 1);
            one[0] = input[0];
            var kept = one[0];
            one.sort();
            if (isFloat && Number.isNaN(kept)) {
                if (!Number.isNaN(one[0])) failures.push(name + ':one');
            } else if (!Object.is(one[0], kept)) {
                failures.push(name + ':one');
            }
            if (!guardBytesOk(oneBytes, guard * 2 + size)) {
                failures.push(name + ':one-guard');
            }
        }
        failures.join(',') || 'ok';
    "#;
    assert_eq!(
        crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
            .expect("shared sorts"),
        "ok"
    );
}

#[test]
fn atomics_revalidates_after_argument_coercion() {
    let load_shrink = r#"
        var ab=new ArrayBuffer(16,{maxByteLength:32});
        var ta=new Int32Array(ab,0,4);
        Atomics.load(ta,{valueOf(){ab.resize(8);return 0}});
    "#;
    let store_shrink = r#"
        var ab=new ArrayBuffer(16,{maxByteLength:32});
        var ta=new Int32Array(ab,0,4);
        Atomics.store(ta,0,{valueOf(){ab.resize(8);return 5}});
    "#;
    for src in [load_shrink, store_shrink] {
        let error = crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
            .expect_err(src);
        assert_eq!(error.kind, ErrorKind::TypeError, "{src}");
    }
    let tracking = r#"
        var ab=new ArrayBuffer(16,{maxByteLength:32});
        var ta=new Int32Array(ab);ta[0]=77;
        Atomics.load(ta,{valueOf(){ab.resize(8);return 0}});
    "#;
    assert_eq!(
        crate::eval_fresh_with_options(tracking, crate::RealmOptions::with_proposals())
            .expect("tracking load"),
        "77"
    );
    let ordinary = r#"
        var ab=new ArrayBuffer(16,{maxByteLength:32});
        var ta=new Int32Array(ab,0,4);
        ta[0]=5;
        [Atomics.store(ta,1,9),Atomics.load(ta,0),Atomics.load(ta,1)].join(',');
    "#;
    assert_eq!(
        crate::eval_fresh_with_options(ordinary, crate::RealmOptions::with_proposals())
            .expect("ordinary access"),
        "9,5,9"
    );
    for op in ["add", "sub", "and", "or", "xor", "exchange"] {
        let src = format!(
            r#"
            var ab=new ArrayBuffer(16,{{maxByteLength:32}});
            var ta=new Int32Array(ab,0,4);
            Atomics.{op}(ta,0,{{valueOf(){{ab.resize(8);return 1}}}});
            "#
        );
        let error = crate::eval_fresh_with_options(&src, crate::RealmOptions::with_proposals())
            .expect_err(&src);
        assert_eq!(error.kind, ErrorKind::TypeError, "{src}");
    }
    let cas = r#"
        var ab=new ArrayBuffer(16,{maxByteLength:32});
        var ta=new Int32Array(ab,0,4);
        Atomics.compareExchange(ta,0,0,{valueOf(){ab.resize(8);return 1}});
    "#;
    let error =
        crate::eval_fresh_with_options(cas, crate::RealmOptions::with_proposals()).expect_err(cas);
    assert_eq!(error.kind, ErrorKind::TypeError, "{cas}");
    let tracking_oob = r#"
        var ab=new ArrayBuffer(16,{maxByteLength:32});
        var ta=new Int32Array(ab);
        Atomics.load(ta,{valueOf(){ab.resize(8);return 2}});
    "#;
    let error = crate::eval_fresh_with_options(tracking_oob, crate::RealmOptions::with_proposals())
        .expect_err(tracking_oob);
    assert_eq!(error.kind, ErrorKind::RangeError, "{tracking_oob}");
    let tracking_store_oob = r#"
        var ab=new ArrayBuffer(16,{maxByteLength:32});
        var ta=new Int32Array(ab);
        Atomics.store(ta,3,{valueOf(){ab.resize(8);return 2}});
    "#;
    let error =
        crate::eval_fresh_with_options(tracking_store_oob, crate::RealmOptions::with_proposals())
            .expect_err(tracking_store_oob);
    assert_eq!(error.kind, ErrorKind::RangeError, "{tracking_store_oob}");
    let detach = r#"
        var ab=new ArrayBuffer(16);
        var ta=new Int32Array(ab,0,4);
        Atomics.store(ta,0,{valueOf(){ab.transfer();return 5}});
    "#;
    let error = crate::eval_fresh_with_options(detach, crate::RealmOptions::with_proposals())
        .expect_err(detach);
    assert_eq!(error.kind, ErrorKind::TypeError, "{detach}");
    let wait = r#"
        var gsab=new SharedArrayBuffer(8,{maxByteLength:16});
        var ta=new Int32Array(gsab);Atomics.store(ta,0,55);
        Atomics.wait(ta,{valueOf(){gsab.grow(16);return 0}},55,0);
    "#;
    assert_eq!(
        crate::eval_fresh_with_options(wait, crate::RealmOptions::with_proposals()).expect("wait"),
        "timed-out"
    );
    let wait_async = r#"
        var gsab=new SharedArrayBuffer(8,{maxByteLength:16});
        var ta=new Int32Array(gsab);Atomics.store(ta,0,55);
        var r=Atomics.waitAsync(ta,{valueOf(){gsab.grow(16);return 0}},55,0);
        r.async+':'+r.value;
    "#;
    assert_eq!(
        crate::eval_fresh_with_options(wait_async, crate::RealmOptions::with_proposals())
            .expect("waitAsync"),
        "false:timed-out"
    );
    let notify = r#"
        var gsab=new SharedArrayBuffer(8,{maxByteLength:16});
        var ta=new Int32Array(gsab);
        Atomics.notify(ta,{valueOf(){gsab.grow(16);return 0}},1);
    "#;
    assert_eq!(
        crate::eval_fresh_with_options(notify, crate::RealmOptions::with_proposals())
            .expect("notify"),
        "0"
    );
}

#[test]
fn atomics_index_validation_matches_v8() {
    let ok = |src: &str| -> String {
        crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
            .unwrap_or_else(|error| panic!("{src}: {error}"))
    };
    let err = |src: &str| -> ErrorKind {
        crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
            .expect_err(src)
            .kind
    };
    let wait_grows_four = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.wait(a,{valueOf(){b.grow(32);return 4}},0,0);
    "#;
    assert_eq!(err(wait_grows_four), ErrorKind::RangeError);
    let wait_value_grows = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.wait(a,0,{valueOf(){b.grow(32);return 0}},0);
    "#;
    assert_eq!(ok(wait_value_grows), "timed-out");
    let wait_timeout_grows = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.wait(a,0,0,{valueOf(){b.grow(32);return 0}});
    "#;
    assert_eq!(ok(wait_timeout_grows), "timed-out");
    let wait_async_value_grows = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        var r=Atomics.waitAsync(a,0,{valueOf(){b.grow(32);return 0}},0);
        r.async+':'+r.value;
    "#;
    assert_eq!(ok(wait_async_value_grows), "false:timed-out");
    let wait_async_timeout_grows = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        var r=Atomics.waitAsync(a,0,0,{valueOf(){b.grow(32);return 0}});
        r.async+':'+r.value;
    "#;
    assert_eq!(ok(wait_async_timeout_grows), "false:timed-out");
    let notify_count_grows = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.notify(a,0,{valueOf(){b.grow(32);return 1}});
    "#;
    assert_eq!(ok(notify_count_grows), "0");
    let wait_async_grows_four = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        var r=Atomics.waitAsync(a,{valueOf(){b.grow(32);return 4}},0,0);
        r.async+':'+r.value;
    "#;
    assert_eq!(err(wait_async_grows_four), ErrorKind::RangeError);
    let notify_grows_four = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.notify(a,{valueOf(){b.grow(32);return 4}},1);
    "#;
    assert_eq!(err(notify_grows_four), ErrorKind::RangeError);
    for op in ["load", "store", "add", "compareExchange"] {
        let call = match op {
            "load" => "Atomics.load(a,{valueOf(){b.grow(32);return 4}})",
            "store" => "Atomics.store(a,{valueOf(){b.grow(32);return 4}},7)",
            "add" => "Atomics.add(a,{valueOf(){b.grow(32);return 4}},7)",
            _ => "Atomics.compareExchange(a,{valueOf(){b.grow(32);return 4}},0,7)",
        };
        let src = format!(
            "var b=new SharedArrayBuffer(8,{{maxByteLength:32}});var a=new Int32Array(b);{call};"
        );
        assert_eq!(err(&src), ErrorKind::RangeError, "{op}");
    }
    let load_no_grow = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.load(a,4);
    "#;
    assert_eq!(err(load_no_grow), ErrorKind::RangeError);
    let wait_no_grow = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.wait(a,4,0,0);
    "#;
    assert_eq!(err(wait_no_grow), ErrorKind::RangeError);

    let zero_wait = r#"
        var b=new SharedArrayBuffer(0,{maxByteLength:4});
        var a=new Int32Array(b);
        Atomics.wait(a,{valueOf(){b.grow(4);return 0}},0,0);
    "#;
    assert_eq!(err(zero_wait), ErrorKind::RangeError);
    let zero_wait_async = r#"
        var b=new SharedArrayBuffer(0,{maxByteLength:4});
        var a=new Int32Array(b);
        var r=Atomics.waitAsync(a,{valueOf(){b.grow(4);return 0}},0,0);
        r.async+':'+r.value;
    "#;
    assert_eq!(err(zero_wait_async), ErrorKind::RangeError);
    let zero_notify = r#"
        var b=new SharedArrayBuffer(0,{maxByteLength:4});
        var a=new Int32Array(b);
        Atomics.notify(a,{valueOf(){b.grow(4);return 0}},1);
    "#;
    assert_eq!(err(zero_notify), ErrorKind::RangeError);
    for op in ["load", "store", "add", "compareExchange"] {
        let call = match op {
            "load" => "Atomics.load(a,{valueOf(){b.grow(4);return 0}})",
            "store" => "Atomics.store(a,{valueOf(){b.grow(4);return 0}},7)",
            "add" => "Atomics.add(a,{valueOf(){b.grow(4);return 0}},7)",
            _ => "Atomics.compareExchange(a,{valueOf(){b.grow(4);return 0}},0,7)",
        };
        let src = format!(
            "var b=new SharedArrayBuffer(0,{{maxByteLength:4}});var a=new Int32Array(b);{call};"
        );
        assert_eq!(err(&src), ErrorKind::RangeError, "{op}");
    }

    let wait_throws = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});var a=new Int32Array(b);
        Atomics.wait(a,{valueOf(){b.grow(32);throw new RangeError('idx')}},0,0);
    "#;
    assert_eq!(err(wait_throws), ErrorKind::RangeError);
    let notify_throws = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});var a=new Int32Array(b);
        Atomics.notify(a,{valueOf(){throw new RangeError('idx')}},1);
    "#;
    assert_eq!(err(notify_throws), ErrorKind::RangeError);
    let load_throws = r#"
        var b=new SharedArrayBuffer(8,{maxByteLength:32});var a=new Int32Array(b);
        Atomics.load(a,{valueOf(){throw new RangeError('idx')}});
    "#;
    assert_eq!(err(load_throws), ErrorKind::RangeError);

    let wait_non_shared = r#"
        var a=new Int32Array(new ArrayBuffer(8));
        Atomics.wait(a,{valueOf(){throw new RangeError('idx')}},0,0);
    "#;
    assert_eq!(err(wait_non_shared), ErrorKind::TypeError);
    let wait_async_non_shared = r#"
        var a=new Int32Array(new ArrayBuffer(8));
        Atomics.waitAsync(a,0,0,0);
    "#;
    assert_eq!(err(wait_async_non_shared), ErrorKind::TypeError);
    let notify_non_shared = r#"
        var a=new Int32Array(new ArrayBuffer(8));
        Atomics.notify(a,0,1);
    "#;
    assert_eq!(ok(notify_non_shared), "0");
    let notify_rab_grow = r#"
        var b=new ArrayBuffer(0,{maxByteLength:4});
        var a=new Int32Array(b);
        Atomics.notify(a,{valueOf(){b.resize(4);return 0}},1);
    "#;
    assert_eq!(err(notify_rab_grow), ErrorKind::RangeError);
    let notify_rab_shrink_index = r#"
        var b=new ArrayBuffer(16,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.notify(a,{valueOf(){b.resize(8);return 2}},1);
    "#;
    assert_eq!(ok(notify_rab_shrink_index), "0");
    let notify_rab_shrink_to_zero = r#"
        var b=new ArrayBuffer(4,{maxByteLength:4});
        var a=new Int32Array(b);
        Atomics.notify(a,{valueOf(){b.resize(0);return 0}});
    "#;
    assert_eq!(ok(notify_rab_shrink_to_zero), "0");
    let notify_rab_shrink_count = r#"
        var b=new ArrayBuffer(16,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.notify(a,0,{valueOf(){b.resize(8);return 1}});
    "#;
    assert_eq!(ok(notify_rab_shrink_count), "0");
    let notify_rab_detach_count = r#"
        var b=new ArrayBuffer(16,{maxByteLength:32});
        var a=new Int32Array(b);
        Atomics.notify(a,0,{valueOf(){b.transfer();return 1}});
    "#;
    assert_eq!(ok(notify_rab_detach_count), "0");

    let big_wait_grows_four = r#"
        var b=new SharedArrayBuffer(16,{maxByteLength:64});
        var a=new BigInt64Array(b);
        Atomics.wait(a,{valueOf(){b.grow(64);return 4}},0n,0);
    "#;
    assert_eq!(err(big_wait_grows_four), ErrorKind::RangeError);
    let big_wait_value_grows = r#"
        var b=new SharedArrayBuffer(16,{maxByteLength:64});
        var a=new BigInt64Array(b);
        Atomics.wait(a,0,{valueOf(){b.grow(64);return 0n}},0);
    "#;
    assert_eq!(ok(big_wait_value_grows), "timed-out");
    let big_wait_async_grows_four = r#"
        var b=new SharedArrayBuffer(16,{maxByteLength:64});
        var a=new BigInt64Array(b);
        var r=Atomics.waitAsync(a,{valueOf(){b.grow(64);return 4}},0n,0);
        r.async+':'+r.value;
    "#;
    assert_eq!(err(big_wait_async_grows_four), ErrorKind::RangeError);
    let big_notify_grows_four = r#"
        var b=new SharedArrayBuffer(16,{maxByteLength:64});
        var a=new BigInt64Array(b);
        Atomics.notify(a,{valueOf(){b.grow(64);return 4}},1);
    "#;
    assert_eq!(err(big_notify_grows_four), ErrorKind::RangeError);
    for op in ["load", "store", "add", "compareExchange"] {
        let call = match op {
            "load" => "Atomics.load(a,{valueOf(){b.grow(64);return 4}})",
            "store" => "Atomics.store(a,{valueOf(){b.grow(64);return 4}},7n)",
            "add" => "Atomics.add(a,{valueOf(){b.grow(64);return 4}},7n)",
            _ => "Atomics.compareExchange(a,{valueOf(){b.grow(64);return 4}},0n,7n)",
        };
        let src = format!(
            r#"
            var b=new SharedArrayBuffer(16,{{maxByteLength:64}});
            var a=new BigInt64Array(b);
            {call};
            "#
        );
        assert_eq!(err(&src), ErrorKind::RangeError, "{op}");
    }
    let big_zero_wait = r#"
        var b=new SharedArrayBuffer(0,{maxByteLength:8});
        var a=new BigInt64Array(b);
        Atomics.wait(a,{valueOf(){b.grow(8);return 0}},0n,0);
    "#;
    assert_eq!(err(big_zero_wait), ErrorKind::RangeError);
    let big_zero_notify = r#"
        var b=new SharedArrayBuffer(0,{maxByteLength:8});
        var a=new BigInt64Array(b);
        Atomics.notify(a,{valueOf(){b.grow(8);return 0}},1);
    "#;
    assert_eq!(err(big_zero_notify), ErrorKind::RangeError);
}
