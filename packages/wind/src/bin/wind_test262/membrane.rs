// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Several realms in one VM. An iframe on a page has a VM of its own, so only the tests need this:
//! the globals of the realms take turns, and a wrapper around each function switches them.

use std::cell::RefCell;

use wind::collections::{FxHashMap, FxHashSet};
use wind::error::{ErrorKind, JsError};
use wind::heap::{FLAG_CTOR, ObjectKind};
use wind::host::{HostHandle, HostHooks, PropDesc};
use wind::module::runtime::take_thrown_value;
use wind::realm::Intrinsics;
use wind::value::{ObjectId, Value};
use wind::vm::{
    GlobalBinding, GlobalIndex, NativeFnPtr, Vm, define_own_property, get_own_property_desc,
    own_property_keys,
};
use wind::Atom;

use crate::realms::{
    RealmHost, call_helper, construct_target, js_string, make_realm_error, target_constructible,
};

#[rustfmt::skip]
#[derive(Default)]
pub(crate) struct RealmState { pub(crate) intrinsics: Intrinsics, globals: Vec<GlobalBinding>, global_index: GlobalIndex, pub(crate) global_object: Option<ObjectId>, pub(crate) hidden_globals: FxHashMap<Atom, Value> }
#[rustfmt::skip]
impl RealmState {
    pub(crate) fn binding(&self, atom: Atom) -> Option<GlobalBinding> {
        self.hidden_globals
            .get(&atom)
            .map(|&value| GlobalBinding::new(atom, value, true))
            .or_else(|| {
                self.global_index
                    .get(atom)
                    .and_then(|slot| self.globals.get(slot as usize).copied())
            })
    }
    pub(crate) fn declare(&mut self, atom: Atom, value: Value) { if let Some(slot) = self.global_index.get(atom) { let b = &mut self.globals[slot as usize]; b.value = value; b.defined = true; return; } self.globals.push(GlobalBinding::new(atom, value, true)); self.global_index.insert(atom, (self.globals.len() - 1) as u32); }
}
/// The form in which other realms know a function. An `in_place` wrapper has also replaced it
/// where its own realm finds it, so that realm has to be given the wrapper as well.
#[derive(Clone, Copy)]
pub(crate) struct WrapperEntry {
    pub(crate) realm: usize,
    pub(crate) target: Value,
    pub(crate) wrapper: ObjectId,
    pub(crate) constructible: bool,
    pub(crate) in_place: bool,
}
#[derive(Default)]
pub(crate) struct RealmTable {
    pub(crate) realms: Vec<RealmState>,
    pub(crate) active: usize,
    pub(crate) function_protos: Vec<Option<ObjectId>>,
    pub(crate) array_ctors: Vec<Option<ObjectId>>,
    pub(crate) factory: Option<Value>,
    pub(crate) set_proto: Option<Value>,
    pub(crate) reflect_construct: Option<NativeFnPtr>,
    pub(crate) wrappers: Vec<WrapperEntry>,
    pub(crate) entries: FxHashMap<ObjectId, usize>, // by the wrapper and by its target
    pub(crate) exposed: FxHashSet<ObjectId>,
    pub(crate) first_test_global: usize,
    pub(crate) agents: bool,
}
thread_local! { static REALMS: RefCell<RealmTable> = RefCell::default(); }

pub(crate) fn table<T>(f: impl FnOnce(&mut RealmTable) -> T) -> T {
    REALMS.with(|cell| f(&mut cell.borrow_mut()))
}

#[rustfmt::skip]
pub(crate) fn take_vm_realm(vm: &mut Vm) -> RealmState { vm.resolve_globals_by_name(); RealmState { intrinsics: vm.intrinsics, globals: std::mem::take(&mut vm.globals), global_index: std::mem::take(&mut vm.global_index), global_object: vm.global_object.take(), hidden_globals: vm.replace_hidden_globals(FxHashMap::default()) } }
#[rustfmt::skip]
pub(crate) fn install_realm(vm: &mut Vm, state: RealmState) { vm.intrinsics = state.intrinsics; vm.globals = state.globals; vm.global_index = state.global_index; vm.global_object = state.global_object; let _ = vm.replace_hidden_globals(state.hidden_globals); }
#[rustfmt::skip]
pub(crate) fn root_realm(vm: &mut Vm, state: &RealmState) { for b in &state.globals { vm.native_objects.push(b.value); } if let Some(g) = state.global_object { vm.native_objects.push(Value::from_object(g)); } for &value in state.hidden_globals.values() { vm.native_objects.push(value); } }
pub(crate) fn active_realm() -> usize {
    table(|table| table.active)
}
pub(crate) fn switch_to(vm: &mut Vm, id: usize) -> usize {
    let prev = active_realm();
    if prev == id {
        return prev;
    }
    let current = take_vm_realm(vm);
    root_realm(vm, &current);
    let target = table(|table| {
        table.realms[prev] = current;
        table.active = id;
        std::mem::take(&mut table.realms[id])
    });
    install_realm(vm, target);
    if id == 0 {
        refresh_globals(vm);
    }
    prev
}
pub(crate) fn restore_realm(vm: &mut Vm, prev: usize) {
    switch_to(vm, prev);
}
/// Global variables are kept in a table next to the global object. Other realms can only write
/// to the object, and the table learns about that when the main realm continues.
fn refresh_globals(vm: &mut Vm) {
    let Some(global) = vm.global_object.map(Value::from_object) else {
        return;
    };
    for index in table(|table| table.first_test_global)..vm.globals.len() {
        let atom = vm.globals[index].atom;
        let Some(name) = vm.atoms.resolve(atom).map(str::to_owned) else {
            continue;
        };
        let name = js_string(vm, &name);
        let property = get_own_property_desc(vm, &mut RealmHost, global, name);
        if let Ok(Some(PropDesc {
            value: Some(value), ..
        })) = property
        {
            vm.globals[index].value = value;
        }
    }
}
/// The entry of `value` when it is a wrapper.
pub(crate) fn wrapper_entry_of(value: Value) -> Option<WrapperEntry> {
    let id = value.as_object()?;
    table(|table| table.wrappers.get(*table.entries.get(&id)?).copied()).filter(|e| e.wrapper == id)
}
pub(crate) fn wrapper_target(value: Value) -> Option<Value> {
    wrapper_entry_of(value).map(|entry| entry.target)
}
/// The realm that a function comes from. Every function inherits from the `Function.prototype`
/// of its realm, classes and generators through others.
fn realm_of(vm: &Vm, value: Value) -> Option<usize> {
    const LONGEST_CHAIN: usize = 64;
    let mut current = value.as_object();
    for _ in 0..LONGEST_CHAIN {
        let id = current?;
        let found = table(|table| table.function_protos.iter().position(|p| *p == Some(id)));
        if found.is_some() {
            return found;
        }
        current = vm.heap.proto_of(id);
    }
    None
}

/// Makes the wrapper that enters `realm` for every call of the function `value`.
pub(crate) fn wrap_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    realm: usize,
    value: Value,
    in_place: bool,
) -> Result<Value, JsError> {
    let Some(id) = value.as_object() else {
        return Ok(value);
    };
    if !wind::vm::is_callable(vm, value) || vm.heap.kind_of(id) == ObjectKind::Proxy {
        return Ok(value);
    }
    let known = table(|table| Some(table.wrappers[*table.entries.get(&id)?].wrapper));
    if let Some(wrapper) = known {
        return Ok(Value::from_object(wrapper));
    }
    vm.native_objects.push(value);
    let proto = vm.heap.proto_of(id);
    let constructible = target_constructible(vm, value);
    let wrapped = if constructible {
        let index = table(|table| table.wrappers.len());
        vm.alloc_host_object(HostHandle::new(index as u32), true)
    } else {
        let factory = table(|table| table.factory);
        call_helper(vm, host, factory, &[Value::from_i32(realm as i32), value])?
    };
    let Some(wrapper) = wrapped.as_object() else {
        return Ok(value);
    };
    let mut header = vm.heap.header(wrapper);
    header.proto = proto;
    if !constructible {
        header.flags &= !FLAG_CTOR;
    }
    vm.heap.set_header(wrapper, &header);
    vm.native_objects.push(wrapped);
    table(|table| {
        let index = table.wrappers.len();
        table.entries.extend([(id, index), (wrapper, index)]);
        table.wrappers.push(WrapperEntry {
            realm,
            target: value,
            wrapper,
            constructible,
            in_place,
        });
    });
    if constructible && vm.heap.kind_of(id) == ObjectKind::Closure {
        expose(vm, host, value)?;
        let prototype = js_string(vm, "prototype");
        let prototype = get_own_property_desc(vm, host, value, prototype)?;
        if let Some(prototype) = prototype.and_then(|desc| desc.value) {
            expose(vm, host, prototype)?;
        }
    }
    Ok(wrapped)
}
/// Replaces the functions in the properties of `object` by their wrappers. All realms share the
/// object itself, so nothing else tells a call of its methods which realm to enter.
fn expose(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, object: Value) -> Result<(), JsError> {
    let Some(id) = object.as_object() else {
        return Ok(());
    };
    let kind = vm.heap.kind_of(id);
    let plain = matches!(
        kind,
        ObjectKind::Ordinary | ObjectKind::Closure | ObjectKind::RegExp
    );
    if !plain || !table(|table| table.exposed.insert(id)) {
        return Ok(());
    }
    vm.native_objects.push(object);
    let keys = own_property_keys(vm, host, object)?;
    vm.native_objects.extend_from_slice(&keys);
    for key in keys {
        let Some(desc) = get_own_property_desc(vm, host, object, key)? else {
            continue;
        };
        let changed = PropDesc {
            value: exposed_function(vm, host, desc.value)?,
            get: exposed_function(vm, host, desc.get)?,
            set: exposed_function(vm, host, desc.set)?,
            ..PropDesc::default()
        };
        if changed != PropDesc::default() {
            define_own_property(vm, host, object, key, &changed)?;
        }
    }
    Ok(())
}
/// The main realm keeps its own functions as they are, because its tests compare them.
fn exposed_function(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    function: Option<Value>,
) -> Result<Option<Value>, JsError> {
    let Some(function) = function.filter(|value| wrapper_entry_of(*value).is_none()) else {
        return Ok(None);
    };
    if !wind::vm::is_callable(vm, function) {
        return Ok(None);
    }
    match realm_of(vm, function) {
        Some(realm) if realm > 0 => wrap_value(vm, host, realm, function, true).map(Some),
        _ => Ok(None),
    }
}
fn is_code(vm: &Vm, value: Value) -> bool {
    let id = value.as_object();
    id.is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Closure)
}
/// Gives an argument the form in which realm `to` knows it. Built-in functions stay as they are,
/// because they use no variables, and so does what they get, because it can come back.
pub(crate) fn pass_in(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    to: usize,
    callee_is_code: bool,
) -> Result<Value, JsError> {
    if let Some(entry) = wrapper_entry_of(value) {
        let own = callee_is_code && entry.realm == to && !entry.in_place;
        return Ok(if own { entry.target } else { value });
    }
    if !is_code(vm, value) {
        return Ok(value);
    }
    match realm_of(vm, value) {
        Some(realm) if realm != to => wrap_value(vm, host, realm, value, false),
        _ => Ok(value),
    }
}
fn pass_all_in(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &[Value],
    to: usize,
    callee_is_code: bool,
) -> Result<Vec<Value>, JsError> {
    let mut passed = Vec::with_capacity(values.len());
    for &value in values {
        passed.push(pass_in(vm, host, value, to, callee_is_code)?);
    }
    Ok(passed)
}
/// Gives a value that realm `to` gets from realm `from` the form in which `to` knows it.
pub(crate) fn pass_out(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    from: usize,
    to: usize,
) -> Result<Value, JsError> {
    if let Some(entry) = wrapper_entry_of(value) {
        let own = entry.realm == to && !entry.in_place;
        return Ok(if own { entry.target } else { value });
    }
    if !wind::vm::is_callable(vm, value) {
        if from != to {
            expose(vm, host, value)?;
        }
        return Ok(value);
    }
    let realm = realm_of(vm, value).unwrap_or(from);
    if realm == to {
        return Ok(value);
    }
    wrap_value(vm, host, realm, value, false)
}
/// Calls the function of `entry` in its own realm.
pub(crate) fn call_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entry: WrapperEntry,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let code = is_code(vm, entry.target);
    let this = pass_in(vm, host, this, entry.realm, code)?;
    let args = pass_all_in(vm, host, args, entry.realm, code)?;
    // This can be the descriptor of a property that no one may change once it is defined, so
    // its functions need their wrappers before that.
    if let Some(&descriptor) = args.get(2).filter(|_| !code) {
        expose(vm, host, descriptor)?;
    }
    let prev = switch_to(vm, entry.realm);
    let result = vm.call_value(entry.target, this, &args, host);
    finish_realm_result(vm, host, prev, result)
}
pub(crate) fn construct_wrapped(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entry: WrapperEntry,
    new_target: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !entry.constructible {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        ));
    }
    let code = is_code(vm, entry.target);
    let args = pass_all_in(vm, host, args, entry.realm, code)?;
    let new_target = wrapper_target(new_target).unwrap_or(new_target);
    let prev = switch_to(vm, entry.realm);
    let result = construct_target(vm, host, entry.target, new_target, &args);
    finish_realm_result(vm, host, prev, result)
}
/// Returns to realm `prev` with what the callee returned or threw.
pub(crate) fn finish_realm_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    prev: usize,
    result: Result<Value, JsError>,
) -> Result<Value, JsError> {
    let error = match result {
        Ok(value) => {
            vm.native_objects.push(value);
            let passed = pass_out(vm, host, value, active_realm(), prev);
            restore_realm(vm, prev);
            return passed;
        }
        Err(error) => error,
    };
    // `new` checks what a derived constructor returned after it has left the constructor, so
    // these two errors come from the realm that used `new`.
    if matches!(
        error.message.as_str(),
        "bad derived return" | "must call super"
    ) {
        restore_realm(vm, prev);
    }
    let thrown = match take_thrown_value(vm, &error) {
        Some(value) => value,
        None => make_realm_error(vm, host, error.kind, &error.message),
    };
    vm.native_objects.push(thrown);
    restore_realm(vm, prev);
    vm.record_thrown_value(error.clone(), thrown);
    Err(error)
}
