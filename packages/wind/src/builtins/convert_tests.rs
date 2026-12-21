// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::error::JsError;
use crate::host::{HostHandle, HostHooks};
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::{Vm, ops};

struct NumberHost;

impl HostHooks<Vm> for NumberHost {
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
    ) -> Result<Value, JsError> {
        Ok(Value::from_i32(3))
    }
}

fn eval_with_host_object(source: &str) -> String {
    let mut realm = Realm::new().expect("realm");
    let object = realm.vm.alloc_host_object(HostHandle::new(41), false);
    let atom = realm.vm.intern("hostObj");
    realm.vm.declare_global(atom, object, true);
    let mut host = NumberHost;
    let value = realm.vm.eval_source(source, &mut host).expect(source);
    let text = ops::to_string_value_with_host(&mut realm.vm, &mut host, value).expect("string");
    let id = text.as_string().expect("string value");
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn split_conversions_use_active_host() {
    let source = "const text = { toString() { return 'a' + hostObj.n + 'b'; } };\
        const sep = { toString() { return String(hostObj.n); } };\
        const limit = { valueOf() { return hostObj.n; } };\
        String.prototype.split.call(text, sep, limit).join()";
    assert_eq!(eval_with_host_object(source), "a,b");
}

#[test]
fn bigint_conversions_use_active_host() {
    let source = "const v = { valueOf() { return hostObj.n; } };\
        const w = { [Symbol.toPrimitive]() { return BigInt(hostObj.n); } };\
        [BigInt(v), BigInt.asUintN(v, 9n), BigInt.asIntN(8, w), (10n).toString(v)].join()";
    assert_eq!(eval_with_host_object(source), "3,1,3,101");
}

#[test]
fn atomics_conversions_use_active_host() {
    let source = "const v = { valueOf() { return hostObj.n; } };\
        const w = { valueOf() { return BigInt(hostObj.n); } };\
        const ta = new Int32Array(new SharedArrayBuffer(16));\
        const big = new BigInt64Array(4);\
        [Atomics.store(ta, v, v), Atomics.add(ta, v, v), Atomics.load(ta, v),\
        Atomics.store(big, v, w), Atomics.compareExchange(big, v, w, 9n), Atomics.load(big, v),\
        Atomics.isLockFree(v), Atomics.wait(ta, v, 0, v), Atomics.notify(ta, v, v)].join()";
    let expected = "3,3,6,3,3,9,false,not-equal,0";
    assert_eq!(eval_with_host_object(source), expected);
}
