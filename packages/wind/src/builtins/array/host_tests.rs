// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::error::JsError;
use crate::host::HostHandle;
use crate::realm::Realm;

struct ArrayHost;
impl HostHooks<Vm> for ArrayHost {
    fn host_is_array(&mut self, _vm: &mut Vm, h: HostHandle) -> Result<bool, JsError> {
        Ok(h == HostHandle::new(7))
    }
    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        Ok(
            if h == HostHandle::new(7) && vm.atoms.resolve(key) == Some("length") {
                Value::from_i32(2)
            } else {
                Value::UNDEFINED
            },
        )
    }
    fn host_get_elem(&mut self, _vm: &mut Vm, _h: HostHandle, idx: u32) -> Result<Value, JsError> {
        Ok(Value::from_i32(idx as i32 + 1))
    }
    fn host_has_prop(&mut self, _vm: &mut Vm, h: HostHandle, _key: Value) -> Result<bool, JsError> {
        Ok(h == HostHandle::new(7))
    }
    fn host_own_keys(&mut self, _vm: &mut Vm, _h: HostHandle) -> Result<Vec<Value>, JsError> {
        Ok(Vec::new())
    }
}

#[test]
fn host_arrays_are_treated_as_arrays() {
    let mut realm = Realm::new().expect("realm");
    let mut host = ArrayHost;
    for (handle, name) in [(7, "hostArr"), (8, "hostObj")] {
        let value = realm.vm.alloc_host_object(HostHandle::new(handle), false);
        let atom = realm.vm.intern(name);
        realm.vm.declare_global(atom, value, true);
    }
    let source = r#"Array.isArray(hostArr) + "|" + Array.isArray(hostObj) + "|" + Array.isArray(new Proxy(hostArr, {})) + "|" + JSON.stringify(hostArr) + "|" + JSON.stringify(hostObj) + "|" + [0].concat(hostArr, hostObj).length + "|" + [[hostArr], hostObj].flat(2).length + "|" + [0].flatMap(() => hostArr)"#;
    let value = realm
        .vm
        .eval_source(source, &mut host)
        .expect("eval host array");
    let text = crate::builtins::to_text(&mut realm.vm, &mut host, value).expect("text");
    assert_eq!(text, "true|false|true|[1,2]|{}|4|3|1,2");
}
