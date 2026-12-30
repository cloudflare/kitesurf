// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Built-in classes that the embedder defines too. One prototype stands for both, so its methods
//! have to work on the embedder's instances, whose internal slots only the embedder can read.

use alloc::borrow::ToOwned;

use crate::atom::Atom;
use crate::builtins::object::{KeyKind, get_global, own_entry, own_keys};
use crate::builtins::promise::call_stateful_function;
use crate::error::JsError;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::value::{ObjectId, Value};

use super::{MagicNativeFnPtr, NativeFnPtr, Vm, get_property};

enum Branded {
    All,
    Except(&'static [&'static str]),
    Only(&'static [&'static str]),
}

const REGEXP_BRANDED: &[&str] = &[
    "exec",
    "compile",
    "source",
    "global",
    "ignoreCase",
    "multiline",
    "dotAll",
    "sticky",
    "unicode",
    "unicodeSets",
    "hasIndices",
];

// Buffers and their views are absent because Wind's constructors cannot read host memory:
// `new view.constructor(view.buffer)` would build an empty view instead of reaching the host.
const CLASSES: [(&str, Branded); 13] = [
    ("Date", Branded::Except(&["toJSON", "[Symbol.toPrimitive]"])),
    ("Map", Branded::All),
    ("Set", Branded::All),
    ("Promise", Branded::Only(&[])),
    ("RegExp", Branded::Only(REGEXP_BRANDED)),
    ("WeakMap", Branded::All),
    ("WeakSet", Branded::All),
    ("WeakRef", Branded::All),
    ("FinalizationRegistry", Branded::All),
    ("AggregateError", Branded::Only(&[])),
    ("Number", Branded::All),
    ("String", Branded::Only(&["toString", "valueOf"])),
    ("Boolean", Branded::All),
];

/// The constructor and prototype of each shared class, in the order of `host_class_names`,
/// so an embedder can index its own constructors and prototypes the same way.
pub type HostClassIds = [[Option<ObjectId>; 2]; CLASSES.len()];

#[optimize(size)]
pub fn host_class_names() -> impl Iterator<Item = &'static str> {
    CLASSES.iter().map(|(name, _)| *name)
}

#[derive(Clone, Copy)]
pub struct NativeFn {
    pub name: Atom,
    pub func: NativeFnPtr,
    pub branded: Option<u8>,
    pub(crate) has_state: bool,
    pub magic: u16,
    pub magic_fn: Option<MagicNativeFnPtr>,
    /// Host natives hold the values they receive in Rust locals until the call returns.
    pub roots_results: bool,
}

impl NativeFn {
    /// Calls the function, using the magic tag when the entry has one.
    #[inline(always)]
    #[optimize(size)]
    pub fn invoke(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        if !self.roots_results {
            return match self.magic_fn {
                Some(magic) => magic(vm, host, this, args, self.magic),
                None => (self.func)(vm, host, this, args),
            };
        }
        let base = vm.enter_host_roots();
        vm.root_temp(this);
        for &arg in args {
            vm.root_temp(arg);
        }
        vm.stress_collect(host);
        let result = match self.magic_fn {
            Some(magic) => magic(vm, host, this, args, self.magic),
            None => (self.func)(vm, host, this, args),
        };
        if let Ok(value) = &result {
            let kept = *value;
            vm.keep_value(kept);
        }
        vm.stress_collect(host);
        vm.exit_host_roots(base);
        result
    }

    #[inline(always)]
    #[optimize(size)]
    pub(super) fn call(
        self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        callee: ObjectId,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        if self.has_state {
            return call_stateful_function(vm, host, callee, args);
        }
        match self.invoke(vm, host, this, args) {
            Err(error) => self.call_host(vm, host, this, args, error),
            result => result,
        }
    }

    // A branded method checks its receiver before anything else, so it had no effect yet.
    // Calling the receiver's own property instead could reenter an override that called us.
    #[cold]
    #[optimize(size)]
    pub(super) fn call_host(
        self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        args: &[Value],
        error: JsError,
    ) -> Result<Value, JsError> {
        let Some(class) = self.branded.filter(|_| is_host_object(vm, this)) else {
            return Err(error);
        };
        let name = vm.atoms.resolve(self.name).unwrap_or("");
        let name = name.strip_prefix("get ").unwrap_or(name).to_owned();
        let (class, _) = CLASSES[usize::from(class)];
        host.host_call_builtin(vm, class, &name, this, args)
            .unwrap_or(Err(error))
    }
}

#[optimize(size)]
fn is_host_object(vm: &Vm, value: Value) -> bool {
    value
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Host)
}

// Copying a host `Date` through ToPrimitive would format it as a string and lose the
// milliseconds, and asking for its time directly would throw for every other object.
#[optimize(size)]
pub(crate) fn host_date_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<f64> {
    if !is_host_object(vm, value) {
        return None;
    }
    let tag = host.host_call_builtin(vm, "Object", "toString", value, &[])?;
    let tag = tag.ok()?.as_string()?;
    if vm.heap.strings.to_rust_string_lossy(tag) != "[object Date]" {
        return None;
    }
    let time = host.host_call_builtin(vm, "Date", "getTime", value, &[])?;
    time.ok()?.as_f64()
}

// This runs during bootstrap because page code can replace the globals and the prototype
// `constructor` later, and a host object must keep mapping to the original class.
#[optimize(size)]
pub(crate) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, intrinsics: &mut Intrinsics) {
    let prototype = vm.atoms.intern("prototype");
    for (index, (name, branded)) in CLASSES.iter().enumerate() {
        let Some(ctor) = get_global(vm, name) else {
            continue;
        };
        let proto = get_property(vm, host, ctor, prototype).ok();
        let Some(proto) = proto.and_then(|proto| proto.as_object()) else {
            continue;
        };
        intrinsics.host_classes[index] = [ctor.as_object(), Some(proto)];
        mark_branded(vm, proto, ctor, index as u8, branded);
    }
    vm.intrinsics = *intrinsics;
}

#[optimize(size)]
fn mark_branded(vm: &mut Vm, proto: ObjectId, ctor: Value, index: u8, branded: &Branded) {
    for key in own_keys(vm, proto) {
        let KeyKind::Atom(atom) = key else { continue };
        let Some(entry) = own_entry(vm, proto, atom) else {
            continue;
        };
        let Some(id) = entry.value.as_object().filter(|_| entry.value != ctor) else {
            continue;
        };
        let header = vm.heap.header(id);
        let Some(native) = vm.natives.get_mut(header.aux_u32 as usize) else {
            continue;
        };
        if header.kind != ObjectKind::NativeFn {
            continue;
        }
        let name = vm.atoms.resolve(native.name).unwrap_or("");
        let name = name.strip_prefix("get ").unwrap_or(name);
        let applies = match branded {
            Branded::All => true,
            Branded::Except(generic) => !generic.contains(&name),
            Branded::Only(names) => names.contains(&name),
        };
        if applies {
            native.branded = Some(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use crate::error::ErrorKind;
    use crate::host::HostHandle;
    use crate::realm::Realm;

    #[derive(Default)]
    struct BuiltinHost {
        declines: bool,
        date: bool,
        calls: Vec<String>,
        proto: Option<ObjectId>,
    }

    impl HostHooks<Vm> for BuiltinHost {
        fn host_call_builtin(
            &mut self,
            vm: &mut Vm,
            class: &str,
            key: &str,
            _this: Value,
            args: &[Value],
        ) -> Option<Result<Value, JsError>> {
            self.calls.push(format!("{class}.{key}/{}", args.len()));
            if self.declines {
                return None;
            }
            let text = match (class, key, self.date) {
                ("Date", "getTime", _) => return Some(Ok(Value::from_i32(1234))),
                ("Object", "toString", true) => "[object Date]",
                _ => "host",
            };
            let id = vm.heap.strings.intern_str(text);
            Some(Ok(Value::from_string(id)))
        }

        fn host_get_prop(
            &mut self,
            _vm: &mut Vm,
            _handle: HostHandle,
            _receiver: Value,
            _key: Atom,
        ) -> Result<Value, JsError> {
            Ok(Value::UNDEFINED)
        }

        fn host_get_own_prop_desc(
            &mut self,
            _vm: &mut Vm,
            _handle: HostHandle,
            _key: Value,
        ) -> Result<Option<crate::host::PropDesc>, JsError> {
            Ok(None)
        }

        fn host_get_proto(
            &mut self,
            _vm: &mut Vm,
            _handle: HostHandle,
        ) -> Result<Option<ObjectId>, JsError> {
            Ok(self.proto)
        }
    }

    fn eval(host: &mut BuiltinHost, source: &str) -> Result<String, JsError> {
        let mut realm = Realm::new()?;
        let object = realm.vm.alloc_host_object(HostHandle::new(9), false);
        let atom = realm.vm.atoms.intern("h");
        realm.vm.declare_global(atom, object, true);
        let value = realm.eval_value(&format!("String({source})"), host)?;
        let id = value.as_string().expect("string");
        Ok(realm.vm.heap.strings.to_rust_string_lossy(id))
    }

    #[test]
    fn branded_methods_reach_the_host_builtin_for_host_receivers() {
        for (source, call) in [
            ("Map.prototype.get.call(h, 1)", "Map.get/1"),
            ("Map.prototype[Symbol.iterator].call(h)", "Map.entries/0"),
            (
                "Object.getOwnPropertyDescriptor(Map.prototype, 'size').get.call(h)",
                "Map.size/0",
            ),
            ("Reflect.apply(Set.prototype.add, h, [1])", "Set.add/1"),
            ("Date.prototype.toISOString.call(h)", "Date.toISOString/0"),
            ("RegExp.prototype.exec.call(h, 'a')", "RegExp.exec/1"),
            (
                "Object.getOwnPropertyDescriptor(RegExp.prototype, 'global').get.call(h)",
                "RegExp.global/0",
            ),
            ("Number.prototype.valueOf.call(h)", "Number.valueOf/0"),
            ("Promise.prototype.then.call(h, 1, 2)", "Promise.then/2"),
            ("Object.prototype.toString.call(h)", "Object.toString/0"),
        ] {
            let mut host = BuiltinHost::default();
            let text = eval(&mut host, source).map_err(|error| error.to_string());
            assert_eq!(text.as_deref(), Ok("host"), "{source}");
            assert_eq!(host.calls, [call], "{source}");
        }
    }

    #[test]
    fn a_declined_host_builtin_keeps_the_receiver_error() {
        for source in [
            "Map.prototype.get.call(h, 1)",
            "Date.prototype.getTime.call(h)",
            "Promise.prototype.then.call(h)",
        ] {
            let mut host = BuiltinHost {
                declines: true,
                ..BuiltinHost::default()
            };
            let error = eval(&mut host, source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
            assert_eq!(host.calls.len(), 1, "{source}");
        }
    }

    #[test]
    fn wind_receivers_and_generic_methods_stay_in_wind() {
        for source in [
            "Map.prototype.get.call(new Set(), 1)",
            "Date.prototype.toJSON.call(h)",
            "Date.prototype[Symbol.toPrimitive].call(h, 'number')",
        ] {
            let mut host = BuiltinHost::default();
            let error = eval(&mut host, source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
            assert_eq!(host.calls, Vec::<String>::new(), "{source}");
        }
    }

    #[test]
    fn awaiting_a_host_promise_subscribes_through_the_host() {
        let mut realm = Realm::new().expect("realm");
        let mut host = BuiltinHost::default();
        let promise_atom = realm.vm.atoms.intern("Promise");
        let promise = realm
            .vm
            .global_binding(promise_atom)
            .expect("promise")
            .value;
        let proto_atom = realm.vm.atoms.intern("prototype");
        let promise_proto = get_property(&mut realm.vm, &mut host, promise, proto_atom)
            .expect("prototype")
            .as_object()
            .expect("prototype object");
        host.proto = Some(promise_proto);
        let object = realm.vm.alloc_host_object(HostHandle::new(9), false);
        let atom = realm.vm.atoms.intern("h");
        realm.vm.declare_global(atom, object, true);
        realm
            .eval_value("async function f() { await h; } f();", &mut host)
            .expect("setup");
        assert_eq!(host.calls.len(), 0, "host promise is wrapped before then");
        crate::builtins::promise::drain_microtasks(&mut realm.vm, &mut host, 64).expect("drain");
        assert_eq!(host.calls, ["Promise.then/2"]);
    }

    #[test]
    fn copying_a_host_date_keeps_its_milliseconds() {
        let mut host = BuiltinHost {
            date: true,
            ..BuiltinHost::default()
        };
        let text = eval(&mut host, "new Date(h).getTime()").expect("date");
        assert_eq!(text, "1234");
    }
}
