// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Built-ins that ask for the prototype of an object of the page, which only the host knows.

use std::collections::HashMap;
use alloc::string::String;

use crate::error::JsError;
use crate::host::{HostHandle, HostHooks, PropDesc};
use crate::realm::Realm;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, ops};

#[derive(Default)]
struct PrototypeHost {
    protos: HashMap<u32, Option<ObjectId>>,
    closed: bool,
}

impl HostHooks<Vm> for PrototypeHost {
    fn host_get_proto(&mut self, _vm: &mut Vm, h: HostHandle) -> Result<Option<ObjectId>, JsError> {
        Ok(self.protos.get(&h.raw()).copied().flatten())
    }

    fn host_get_own_prop_desc(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        Ok(None)
    }

    fn host_set_proto(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        proto: Option<ObjectId>,
    ) -> Result<bool, JsError> {
        if !self.closed {
            self.protos.insert(h.raw(), proto);
        }
        Ok(!self.closed)
    }

    fn host_is_extensible(&mut self, _vm: &mut Vm, _h: HostHandle) -> Result<bool, JsError> {
        Ok(!self.closed)
    }
}

/// The page has a `node`, whose prototype is the page object `base`.
fn eval(host: &mut PrototypeHost, source: &str) -> String {
    let mut realm = Realm::new().expect("realm");
    let mut declare = |handle: u32, name: &str| {
        let object = realm.vm.alloc_host_object(HostHandle::new(handle), false);
        let atom = realm.vm.intern(name);
        realm.vm.declare_global(atom, object, true);
        object
    };
    declare(1, "node");
    let base = declare(2, "base");
    host.protos.insert(1, base.as_object());
    let value: Value = realm.vm.eval_source(source, host).expect("eval");
    let text = ops::to_string_value_with_host(&mut realm.vm, host, value).expect("string");
    let id = text.as_string().expect("string value");
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn a_new_prototype_of_a_page_object_reaches_the_page() {
    let source = "const mine = { hello: 1 }, seen = [];
        const get = (o) => [mine, null].indexOf(Object.getPrototypeOf(o));
        seen.push(Object.setPrototypeOf(node, mine) === node, get(node));
        seen.push(Object.setPrototypeOf(node, null) === node, get(node));
        Object.getOwnPropertyDescriptor(Object.prototype, '__proto__').set.call(node, mine);
        seen.push(get(node)); Object.preventExtensions(node);
        try { Object.setPrototypeOf(node, null) } catch (e) { seen.push(e.name) }
        seen.push(get(node)); seen.join()";
    let expected = "true,0,true,1,0,TypeError,0";
    assert_eq!(eval(&mut PrototypeHost::default(), source), expected);
}

#[test]
fn a_page_object_can_refuse_a_new_prototype() {
    let mut host = PrototypeHost {
        closed: true,
        ..PrototypeHost::default()
    };
    let source =
        "const seen = []; try { Object.setPrototypeOf(node, {}) } catch (e) { seen.push(e.name) }
        seen.push(Object.getPrototypeOf(node) === base, Object.isExtensible(node)); seen.join()";
    assert_eq!(eval(&mut host, source), "TypeError,true,false");
}

#[test]
fn is_prototype_of_follows_the_prototypes_of_page_objects() {
    let source = "const is = (p, o) => Object.prototype.isPrototypeOf.call(p, o), mine = {};
        Object.setPrototypeOf(base, mine);
        [is(base, node), is(mine, node), is(node, base), is({}, node), is(base, Object.create(node)),
         is(base, new Proxy(node, {})), is(base, 1), is(1, node), Object.isExtensible(node)].join()";
    let expected = "true,true,false,false,true,true,false,false,true";
    assert_eq!(eval(&mut PrototypeHost::default(), source), expected);
}

#[test]
fn a_non_extensible_page_object_compares_its_host_prototype() {
    let source = "Object.preventExtensions(node);
        const same = Object.setPrototypeOf(node, base) === node;
        let threw = false;
        try { Object.setPrototypeOf(node, null) } catch (e) { threw = e.name === 'TypeError' }
        [same, threw, Reflect.setPrototypeOf(node, base), Reflect.setPrototypeOf(node, null),
         Object.getPrototypeOf(node) === base].join()";
    assert_eq!(
        eval(&mut PrototypeHost::default(), source),
        "true,true,true,false,true"
    );
}
