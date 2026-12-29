// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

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
    let mut realm = Realm::with_proposals().expect("realm");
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

#[test]
fn typed_array_conversions_use_active_host() {
    let source = "const v = { valueOf() { return hostObj.n; } };\
        const w = { valueOf() { return BigInt(hostObj.n); } };\
        const cmp = (a, b) => ({ valueOf() { return (b - a) * hostObj.n; } });\
        const a = Uint8Array.of(1, 2, 3, 4, 5, 6);\
        const b = new Uint8Array(5); b.set([v, v], v);\
        [new Uint8Array(new ArrayBuffer(8), 0, v).length,\
        new Uint8Array(new ArrayBuffer(8), v, v).byteOffset,\
        new Uint8Array({ length: v, 0: v }).join(''), new Uint8Array([v]).join(),\
        new BigInt64Array([w]).join(), Uint8Array.from({ length: v, 0: v }).join(''),\
        Uint8Array.from([1], () => v).join(), Uint8Array.of(v).join(), a.at(v),\
        a.slice(v).join(''), a.subarray(v).join(''), a.subarray(0, v).join(''),\
        a.indexOf(4, v), a.lastIndexOf(4, v), a.includes(1, v), a.with(v, v).join(''),\
        b.join(''), new Uint8Array(6).fill(v, v).join(''),\
        new Uint8Array(4).fill(1, 0, v).join(''),\
        Uint8Array.of(1, 2, 3, 4, 5).copyWithin(v, 0, v).join(''),\
        Uint8Array.of(1, 3, 2).sort(cmp).join(''), Uint8Array.of(1, 3, 2).toSorted(cmp).join(''),\
        Uint8Array.of(1, 2).map(() => v).join(''),\
        new BigInt64Array(2).fill(w).join('')].join('|')";
    let expected = "3|3|300|3|3|300|3|3|4|456|456|123|3|3|false|123356|00033|000333|1110|12312|\
        321|321|33|33";
    assert_eq!(eval_with_host_object(source), expected);
}

#[test]
fn buffer_and_data_view_conversions_use_active_host() {
    let source = "const v = { valueOf() { return hostObj.n; } };\
        const w = { valueOf() { return BigInt(hostObj.n); } };\
        const d = new DataView(new ArrayBuffer(8), v); d.setUint8(v, v);\
        const e = new DataView(new ArrayBuffer(8)); e.setBigInt64(0, w);\
        const r = new ArrayBuffer(1, { maxByteLength: 8 }); r.resize(v);\
        const g = new SharedArrayBuffer(1, { maxByteLength: 8 }); g.grow(v);\
        [new ArrayBuffer(v).byteLength, new ArrayBuffer(1, { maxByteLength: v }).maxByteLength,\
        new SharedArrayBuffer(v).byteLength, d.byteOffset, d.getUint8(v),\
        new DataView(new ArrayBuffer(8), 1, v).byteLength, e.getBigInt64(0), r.byteLength,\
        g.byteLength, new ArrayBuffer(8).slice(v).byteLength,\
        new ArrayBuffer(8).slice(0, v).byteLength,\
        new ArrayBuffer(8).sliceToImmutable(v).byteLength,\
        new ArrayBuffer(8).transfer(v).byteLength,\
        new ArrayBuffer(8).transferToFixedLength(v).byteLength,\
        new ArrayBuffer(8).transferToImmutable(v).byteLength,\
        new SharedArrayBuffer(8).slice(v).byteLength].join('|')";
    let expected = "3|3|3|3|3|3|3|3|3|5|3|5|3|3|3|5";
    assert_eq!(eval_with_host_object(source), expected);
}

#[test]
fn to_text_uses_the_passed_host_for_host_objects() {
    use crate::host::{HostHandle, HostHooks};
    use crate::realm::Realm;
    use crate::value::Value;
    use crate::vm::Vm;
    struct ProbeHost {
        gets: usize,
    }
    impl HostHooks<Vm> for ProbeHost {
        fn host_get_prop(
            &mut self,
            _vm: &mut Vm,
            _h: HostHandle,
            _recv: Value,
            _key: Atom,
        ) -> Result<Value, JsError> {
            self.gets += 1;
            Ok(Value::UNDEFINED)
        }
    }
    let realm = Realm::new().expect("realm");
    let mut vm = realm.vm;
    let object = vm.alloc_host_object(HostHandle::new(1), false);
    let mut host = ProbeHost { gets: 0 };
    let error = crate::builtins::to_text(&mut vm, &mut host, object).expect_err("no primitive");
    assert!(error.message.contains("primitive"), "{}", error.message);
    assert!(host.gets >= 1, "the passed host was consulted");
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
#[derive(Clone, Copy)]
enum ProbeResult {
    Number(i32),
    Float(f64),
    Text(&'static str),
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
struct ConversionHost {
    callable: Value,
    result: Value,
    primitive_gets: usize,
    conversions: usize,
    other_gets: usize,
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
impl HostHooks<Vm> for ConversionHost {
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        if key == Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE) {
            self.primitive_gets += 1;
            Ok(self.callable)
        } else {
            self.other_gets += 1;
            Ok(Value::UNDEFINED)
        }
    }

    fn host_call(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        self.conversions += 1;
        Ok(self.result)
    }
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
fn conversion_result(vm: &mut Vm, result: ProbeResult) -> Value {
    match result {
        ProbeResult::Number(value) => Value::from_i32(value),
        ProbeResult::Float(value) => Value::from_number(value),
        ProbeResult::Text(text) => crate::builtins::sval(vm, text),
    }
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
fn assert_single_conversion(source: &str, result: ProbeResult, expected: &str) {
    let mut realm = Realm::with_proposals().expect("realm");
    let callable = realm.vm.alloc_host_object(HostHandle::new(51), true);
    realm.vm.root_temp(callable);
    let object = realm.vm.alloc_host_object(HostHandle::new(52), false);
    realm.vm.root_temp(object);
    let atom = realm.vm.intern("hostObj");
    realm.vm.declare_global(atom, object, true);
    let result = conversion_result(&mut realm.vm, result);
    realm.vm.root_temp(result);
    let mut host = ConversionHost {
        callable,
        result,
        primitive_gets: 0,
        conversions: 0,
        other_gets: 0,
    };
    let value = realm.vm.eval_source(source, &mut host).expect(source);
    assert_eq!(
        host.primitive_gets, 1,
        "{source}: ToPrimitive looked up once"
    );
    assert_eq!(host.conversions, 1, "{source}: conversion ran once");
    let text = crate::builtins::to_text(&mut realm.vm, &mut crate::DefaultHost, value)
        .expect("result text");
    assert_eq!(text, expected, "{source}");
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
#[test]
fn every_builtin_group_converts_a_host_object_once() {
    assert_single_conversion("/x/.test(hostObj)", ProbeResult::Text("x"), "true");
    assert_single_conversion(
        "new Error(hostObj).message",
        ProbeResult::Text("boom"),
        "boom",
    );
    assert_single_conversion("Date.parse(hostObj)", ProbeResult::Text("x"), "NaN");
    assert_single_conversion(
        "JSON.isRawJSON(JSON.rawJSON(hostObj))",
        ProbeResult::Text("1"),
        "true",
    );
    assert_single_conversion(
        "Symbol.for(hostObj).description",
        ProbeResult::Text("key"),
        "key",
    );
    assert_single_conversion("\"abc\".includes(hostObj)", ProbeResult::Text("b"), "true");
    assert_single_conversion("Number(hostObj)", ProbeResult::Number(7), "7");
    assert_single_conversion("Math.floor(hostObj)", ProbeResult::Float(7.5), "7");
    assert_single_conversion(
        "Array.from({ length: hostObj }).length",
        ProbeResult::Number(2),
        "2",
    );
    assert_single_conversion("Uint8Array.of(hostObj)[0]", ProbeResult::Number(2), "2");
    #[cfg(feature = "intl")]
    assert_single_conversion(
        "new Intl.NumberFormat(\"en\", { style: hostObj }).format(1)",
        ProbeResult::Text("decimal"),
        "1",
    );
    #[cfg(feature = "temporal")]
    assert_single_conversion(
        "Temporal.Duration.from({ days: hostObj }).days",
        ProbeResult::Number(2),
        "2",
    );
    assert_single_conversion(
        "encodeURIComponent(hostObj)",
        ProbeResult::Text("a b"),
        "a%20b",
    );
}
