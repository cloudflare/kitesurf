// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::error::JsError;
use crate::host::{HostHandle, HostHooks, PropDesc};
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::{Vm, ops};

#[derive(Default)]
struct ObjectHost {
    own_keys_calls: u32,
    desc_calls: u32,
    get_calls: u32,
    last_handle: Option<HostHandle>,
}

impl HostHooks<Vm> for ObjectHost {
    fn host_own_keys(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Vec<Value>, JsError> {
        self.own_keys_calls += 1;
        self.last_handle = Some(h);
        let mut keys = Vec::new();
        for key in ["a", "b"] {
            keys.push(Value::from_string(vm.heap.strings.intern_str(key)));
        }
        Ok(keys)
    }

    fn host_get_own_prop_desc(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        self.desc_calls += 1;
        let Some(id) = key.as_string() else {
            return Ok(None);
        };
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let value = match text.as_str() {
            "a" => 1,
            "b" => 2,
            _ => return Ok(None),
        };
        Ok(Some(PropDesc::data(
            Value::from_i32(value),
            true,
            true,
            true,
        )))
    }

    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        self.get_calls += 1;
        let text = vm.atoms.resolve(key).unwrap_or("").to_owned();
        let value = match text.as_str() {
            "a" => 1,
            "b" => 2,
            _ => 0,
        };
        Ok(Value::from_i32(value))
    }
}

fn eval(realm: &mut Realm, host: &mut ObjectHost, source: &str) -> String {
    let value = realm.vm.eval_source(source, host).expect("eval");
    let text = ops::to_string_value(&mut realm.vm, value).expect("string");
    let id = text.as_string().expect("string value");
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn object_builtins_route_host_keys_and_descriptors() {
    let mut realm = Realm::new().expect("realm");
    let mut host = ObjectHost::default();
    let object = realm.vm.alloc_host_object(HostHandle::new(21), false);
    let atom = realm.vm.intern("hostObj");
    realm.vm.declare_global(atom, object, true);
    let result = eval(
        &mut realm,
        &mut host,
        r#"(function () {
          const keys = Object.keys(hostObj);
          const names = Object.getOwnPropertyNames(hostObj);
          const values = Object.values(hostObj);
          const entries = Object.entries(hostObj);
          const desc = Object.getOwnPropertyDescriptor(hostObj, "a");
          const target = {};
          Object.assign(target, hostObj);
          return [
            keys.join(","),
            names.join(","),
            values.join(","),
            entries.map(function (entry) { return entry.join(":"); }).join(";"),
            desc.value, desc.writable, desc.enumerable, desc.configurable,
            target.a + ":" + target.b,
          ].join("|");
        })()"#,
    );
    assert_eq!(result, "a,b|a,b|1,2|a:1;b:2|1|true|true|true|1:2");
    assert_eq!(
        (host.own_keys_calls, host.desc_calls, host.get_calls),
        (5, 1, 6)
    );
    assert_eq!(host.last_handle, Some(HostHandle::new(21)));
    let before = (host.own_keys_calls, host.desc_calls, host.get_calls);
    let plain = eval(
        &mut realm,
        &mut host,
        r#"Object.keys({ x: 1, y: 2 }).join(",") + "|" +
           Object.getOwnPropertyDescriptor({ z: 9 }, "z").value + "|" +
           Object.assign({}, { m: 4 }).m"#,
    );
    assert_eq!(plain, "x,y|9|4");
    assert_eq!(
        (host.own_keys_calls, host.desc_calls, host.get_calls),
        before
    );
}

#[test]
fn object_builtins_route_proxy_traps() {
    let mut realm = Realm::new().expect("realm");
    let mut host = ObjectHost::default();
    let result = eval(
        &mut realm,
        &mut host,
        r#"(function () {
          let ownKeysCalls = 0;
          let gopdCalls = 0;
          const target = { a: 1, b: 2 };
          const proxy = new Proxy(target, {
            ownKeys: function (t) {
              ownKeysCalls += 1;
              return ["a", "b", "hidden"];
            },
            getOwnPropertyDescriptor: function (t, k) {
              gopdCalls += 1;
              if (k === "hidden") {
                return { value: 0, enumerable: false, configurable: true };
              }
              return Reflect.getOwnPropertyDescriptor(t, k);
            },
          });
          const keys = Object.keys(proxy).join(",");
          const names = Object.getOwnPropertyNames(proxy).join(",");
          const hidden = Object.getOwnPropertyDescriptor(proxy, "hidden");
          const assigned = Object.assign({}, proxy);
          return [
            keys, names, hidden.value, hidden.enumerable,
            assigned.a, assigned.b, assigned.hidden === undefined,
            ownKeysCalls, gopdCalls,
          ].join("|");
        })()"#,
    );
    assert_eq!(result, "a,b|a,b,hidden|0|false|1|2|true|3|7");
    assert_eq!(
        (host.own_keys_calls, host.desc_calls, host.get_calls),
        (0, 0, 0)
    );
}
