// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Proxy` exotic object: traps, invariants, and `Proxy.revocable`.
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::collections::FxHashSet;
use crate::atom::Atom;
use crate::compiler::bytecode::ChunkFlags;
use crate::error::{ErrorKind, JsError, error_parts};
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR, ObjectKind, ObjHeader, ProxyData, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::call_text::not_constructible;
use crate::vm::plain_object;
use crate::vm::Vm;
use super::reflect::{
    atom_key, complete_descriptor, desc_is_accessor, ensure_dict, object_define_own, object_delete,
    object_get, object_get_own_descriptor, object_get_proto, object_has, object_is_extensible,
    object_own_keys, object_prevent_extensions, object_set, object_set_proto,
};
pub(crate) use super::object::descriptor::to_property_descriptor;
use super::describe::value_text;
use super::object::define_data;
use super::{
    FLAG_NON_CONSTRUCTIBLE, R, arg, ctor, err, fresh_object, make_array_owned, method, sval,
    to_bool, with_roots,
};
mod array_like;
pub(crate) mod checks;
pub(crate) use checks::{
    create_list_from_array_like, from_property_descriptor, is_compatible_descriptor,
    merge_descriptor,
};
pub(crate) use array_like::stored_length;
const CTOR_FLAGS: u16 = FLAG_CTOR | FLAG_NON_CONSTRUCTIBLE;
pub(crate) const PROXY_TRAP_SLOTS: usize = 16;

/// One direct-mapped cached handler trap. `shape_proto` matches `ObjHeader`'s first u64
/// (handler shape + `[[Prototype]]`), and `epoch` guards mutations on the prototype chain.
#[derive(Clone, Copy)]
pub(crate) struct ProxyTrapEntry {
    pub(crate) key: u64,
    pub(crate) shape_proto: u64,
    pub(crate) epoch: u64,
    pub(crate) trap: Value,
}

impl ProxyTrapEntry {
    pub(crate) const EMPTY: Self = Self {
        key: 0,
        shape_proto: 0,
        epoch: 0,
        trap: Value::UNDEFINED,
    };
}

#[inline(always)]
fn trap_cache_slot(handler: u32, idx: usize) -> usize {
    let mixed = handler.wrapping_mul(0x9E37_79B1) ^ (idx as u32).wrapping_mul(0x85EB_CA6B);
    ((mixed >> 16) as usize) & (PROXY_TRAP_SLOTS - 1)
}

#[inline(always)]
pub(crate) fn probe_cached_trap(
    vm: &Vm,
    handler: u32,
    idx: usize,
    shape_proto: u64,
) -> Option<Option<Value>> {
    let table = vm.proto_cache.proxy_traps.as_deref()?;
    let entry = &table[trap_cache_slot(handler, idx)];
    let key = u64::from(handler) | ((idx as u64) << 32);
    if entry.key != key
        || entry.shape_proto != shape_proto
        || entry.epoch != vm.heap.shapes.global_proto_epoch()
    {
        return None;
    }
    let trap = entry.trap;
    Some((!trap.is_nullish()).then_some(trap))
}

/// Caches a trap read from the handler's prototype chain, guarded by the handler's
/// shape+prototype word and the global prototype epoch.
pub(crate) fn cache_trap(vm: &mut Vm, handler: u32, idx: usize, shape_proto: u64, trap: Value) {
    let key = u64::from(handler) | ((idx as u64) << 32);
    let epoch = vm.heap.shapes.global_proto_epoch();
    let table = vm
        .proto_cache
        .proxy_traps
        .get_or_insert_with(|| Box::new([ProxyTrapEntry::EMPTY; PROXY_TRAP_SLOTS]));
    table[trap_cache_slot(handler, idx)] = ProxyTrapEntry {
        key,
        shape_proto,
        epoch,
        trap,
    };
}
fn type_error(message: &str) -> JsError {
    err(ErrorKind::TypeError, message)
}
fn root_descriptor(vm: &mut Vm, desc: &PropDesc) {
    for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
        vm.root_temp(value);
    }
}
fn key_text(vm: &Vm, atom: Atom) -> String {
    let text = match atom.symbol_id() {
        Some(symbol) => value_text(vm, Value::from_symbol(symbol)),
        None => vm.atoms.resolve(atom).unwrap_or("").to_owned(),
    };
    format!("'{text}'")
}
fn quoted_value(vm: &Vm, value: Value) -> String {
    format!("'{}'", value_text(vm, value))
}
pub(crate) fn same_value(vm: &Vm, left: Value, right: Value) -> bool {
    if left == right {
        return true;
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return vm.heap.strings.same_text(a, b);
    }
    if let (Some(a), Some(b)) = (left.as_bigint(), right.as_bigint()) {
        return vm.heap.bigint(a) == vm.heap.bigint(b);
    }
    Value::same_value(left, right)
}
pub(crate) use crate::vm::ops::value_to_atom as key_to_atom;
fn closure_constructible(vm: &Vm, header: ObjHeader) -> bool {
    let flags = crate::vm::upvalue::closure_chunk(header).and_then(|chunk| vm.chunk_flags(chunk));
    let non_ctor =
        ChunkFlags::ARROW | ChunkFlags::GENERATOR | ChunkFlags::ASYNC | ChunkFlags::METHOD;
    header.flags & FLAG_NON_CONSTRUCTIBLE == 0 && flags.is_some_and(|flags| flags.0 & non_ctor == 0)
}
fn callable_target(vm: &Vm, value: Value, construct: bool) -> bool {
    let current = value;
    let Some(id) = current.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Proxy {
        return if construct {
            header.flags & FLAG_CTOR != 0
        } else {
            header.flags & FLAG_CALLABLE != 0
        };
    }
    match header.kind {
        ObjectKind::Closure => !construct || closure_constructible(vm, header),
        ObjectKind::NativeFn => !construct || header.flags & CTOR_FLAGS == FLAG_CTOR,
        ObjectKind::Host => {
            let callable = header.flags & FLAG_CALLABLE != 0;
            callable && (!construct || header.flags & FLAG_CTOR != 0)
        }
        _ => !construct && header.flags & FLAG_CALLABLE != 0,
    }
}
pub(crate) fn is_callable_value(vm: &Vm, value: Value) -> bool {
    callable_target(vm, value, false)
}
pub(crate) fn is_constructor_value(vm: &Vm, value: Value) -> bool {
    callable_target(vm, value, true)
}
pub(crate) fn call_function(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    args: &[Value],
) -> R<Value> {
    call_function_weighted(vm, host, callee, this, args, 1)
}
fn call_function_weighted(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this: Value,
    args: &[Value],
    weight: u32,
) -> R<Value> {
    if let Some(id) = callee.as_object()
        && super::reflect::is_proxy(vm, id)
    {
        return proxy_apply(vm, host, id, this, args);
    }
    vm.call_value_weighted(callee, this, args, host, weight)
}
/// RAII depth guard required to dispatch any Proxy trap or chain hop.
struct ProxyTrapGuard<'a> {
    guard: crate::vm::NativeCallGuard<'a>,
}

impl<'a> ProxyTrapGuard<'a> {
    fn enter(vm: &'a mut Vm) -> R<Self> {
        let guard = crate::vm::NativeCallGuard::enter(vm)
            .ok_or_else(|| err(ErrorKind::RangeError, "Maximum call stack size exceeded"))?;
        Ok(Self { guard })
    }

    #[inline(always)]
    fn vm(&mut self) -> &mut Vm {
        &mut *self.guard.vm
    }
}

/// Enters `ProxyTrapGuard` and a root frame for all 13 Proxy internal methods.
fn with_proxy_trap_guard<T>(vm: &mut Vm, f: impl FnOnce(&mut ProxyTrapGuard<'_>) -> R<T>) -> R<T> {
    let mut guard = ProxyTrapGuard::enter(vm)?;
    let base = guard.vm().enter_roots();
    let result = f(&mut guard);
    guard.vm().exit_roots(base);
    result
}

/// Returns the `proxies` arena index only when `header` has `ObjectKind::Proxy`.
#[inline(always)]
pub(crate) fn proxy_data_id(header: ObjHeader) -> Option<u32> {
    (header.kind == ObjectKind::Proxy).then_some(header.payload as u32)
}

#[cold]
fn call_trap(
    guard: &mut ProxyTrapGuard<'_>,
    host: &mut dyn HostHooks<Vm>,
    trap: Value,
    handler: Value,
    args: &[Value],
) -> R<Value> {
    let vm = guard.vm();
    if let Some(result) = crate::vm::call_plain_trap(vm, host, trap, handler, args) {
        return result;
    }
    call_function_weighted(vm, host, trap, handler, args, 2)
}
pub(crate) fn construct_function(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    args: &[Value],
    new_target: Value,
) -> R<Value> {
    vm.construct_value_with_target(host, target, args, new_target)
}

fn fresh_ordinary(vm: &mut Vm) -> ObjectId {
    fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    )
}
fn active_proxy(vm: &Vm, id: ObjectId) -> R<(u32, ProxyData)> {
    let Some(raw) = proxy_data_id(vm.heap.header(id)) else {
        return Err(type_error("invalid proxy object"));
    };
    let Some(data) = vm.heap.proxies.get_raw(raw).copied() else {
        return Err(type_error("invalid proxy object"));
    };
    if data.revoked || !data.target.is_object() || !data.handler.is_object() {
        return Err(type_error("Cannot perform operation on a revoked proxy"));
    }
    Ok((raw, data))
}
fn get_trap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: Value,
    atom: Atom,
) -> R<Option<Value>> {
    let value = if let Some(handler_id) = handler.as_object()
        && let Some(value) = plain_object::read_cached(vm, handler_id, atom)
    {
        value
    } else {
        let Some(guard) = crate::vm::NativeCallGuard::enter(vm) else {
            return Err(err(
                ErrorKind::RangeError,
                "Maximum call stack size exceeded",
            ));
        };
        let vm = &mut *guard.vm;
        object_get(vm, host, handler, atom, handler)?
    };
    if value.is_nullish() {
        return Ok(None);
    }
    if !is_callable_value(vm, value) {
        let name = vm.atoms.resolve(atom).unwrap_or("");
        return Err(error_parts(
            ErrorKind::TypeError,
            &["proxy handler trap ", name, " is not a function"],
        ));
    }
    Ok(Some(value))
}
enum Hop {
    Trap { data: ProxyData, trap: Value },
    Target(Value),
}
fn hop(
    guard: &mut ProxyTrapGuard<'_>,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    trap: Atom,
) -> R<Hop> {
    let vm = guard.vm();
    let mut current = id;
    loop {
        let roots = vm.heap.roots.len();
        vm.root_temp(Value::from_object(current));
        vm.charge_work(1)?;
        let (payload, data) = active_proxy(vm, current)?;
        vm.root_temp(data.target);
        vm.root_temp(data.handler);
        let trap = match plain_object::read_trap(vm, payload, data, trap) {
            Some(Some(trap)) if is_callable_value(vm, trap) => Some(trap),
            Some(None) => None,
            _ => get_trap(vm, host, data.handler, trap)?,
        };
        if let Some(trap) = trap {
            vm.root_temp(trap);
            return Ok(Hop::Trap { data, trap });
        }
        match data.target.as_object() {
            Some(next) if super::reflect::is_proxy(vm, next) => {
                current = next;
                vm.heap.roots.truncate(roots);
            }
            _ => return Ok(Hop::Target(data.target)),
        }
    }
}

/// Whether a definition on `receiver` goes straight to `target`. It does for a proxy that only
/// watches reads and assignments, whose `set` trap mostly ends with `Reflect.set`.
pub(crate) fn defines_on(vm: &mut Vm, receiver: Value, target: ObjectId) -> bool {
    plain_object::proxy_defines_on(vm, receiver, target)
}
fn target_has_call(vm: &Vm, target: Value) -> bool {
    match target.as_object() {
        Some(id) if vm.heap.kind_of(id) == ObjectKind::Proxy => {
            vm.heap.header(id).flags & FLAG_CALLABLE != 0
        }
        _ => is_callable_value(vm, target),
    }
}
fn create_proxy(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    handler: Value,
) -> R<Value> {
    let _ = host;
    if !target.is_object() || !handler.is_object() {
        return Err(type_error(
            "Cannot create proxy with a non-object as target or handler",
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(handler);
        let data = ProxyData::new(target, handler);
        let raw = vm.heap.proxies.alloc_raw(data);
        let mut header = ObjHeader::new(ObjectKind::Proxy);
        if target_has_call(vm, target) {
            header.flags |= FLAG_CALLABLE;
        }
        if is_constructor_value(vm, target) {
            header.flags |= FLAG_CTOR;
        }
        header.shape = ShapeId::PROXY;
        header.payload = u64::from(raw);
        let id = vm.rooted_alloc_object(SlabClass::Class0, header);
        Ok(Value::from_object(id))
    })
}
fn revoke_proxy_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = arg(args, 0).as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let Some(raw) = proxy_data_id(vm.heap.header(id)) else {
        return Ok(Value::UNDEFINED);
    };
    if let Some(mut data) = vm.heap.proxies.get_raw_mut(raw) {
        data.revoked = true;
        data.target = Value::NULL;
        data.handler = Value::NULL;
        data.trap_slots = [0xFF; 3];
        data.handler_shape = ShapeId::EMPTY;
    }
    Ok(Value::UNDEFINED)
}
fn reset_fn_meta(vm: &mut Vm, value: Value, name: &str, length: u32, non_ctor: bool) -> R<()> {
    let Some(id) = value.as_object() else {
        return Ok(());
    };
    let raw = ensure_dict(vm, id)?;
    let name_atom = Atom::NAME;
    let length_atom = Atom::LENGTH;
    let proto_atom = Atom::PROTOTYPE;
    let name_value = sval(vm, name);
    {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) else {
            return Ok(());
        };
        dict.remove(name_atom);
        dict.remove(length_atom);
        dict.remove(proto_atom);
        let flags = PropertyFlags::CONFIGURABLE;
        let length_value = Value::from_i32(length as i32);
        dict.insert(length_atom, flags, length_value, Value::UNDEFINED);
        dict.insert(name_atom, flags, name_value, Value::UNDEFINED);
    }
    if non_ctor {
        let mut header = vm.heap.header(id);
        header.flags |= FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(id, &header);
    }
    Ok(())
}
fn proxy_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let proxy =
        super::object::get_global(vm, "Proxy").ok_or_else(|| type_error("uninitialized"))?;
    if this.to_bits() != proxy.to_bits() {
        if crate::vm::context_new_target(vm, this).is_none() {
            return Err(type_error("Proxy constructor requires 'new'"));
        }
        crate::vm::mark_new_target_prototype_read(vm, host, this);
    }
    create_proxy(vm, host, arg(args, 0), arg(args, 1))
}
fn proxy_revocable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let proxy = create_proxy(vm, host, arg(args, 0), arg(args, 1))?;
    with_roots(vm, |vm| {
        vm.root_temp(proxy);
        let factory_atom = vm.atoms.intern("__ks_proxy_revoke_factory");
        let factory = vm
            .hidden_global(factory_atom)
            .ok_or_else(|| type_error("uninitialized"))?;
        let native_atom = vm.atoms.intern("__ks_proxy_revoke_native");
        let native = vm
            .hidden_global(native_atom)
            .ok_or_else(|| type_error("uninitialized"))?;
        let revoke = call_function(vm, host, factory, Value::UNDEFINED, &[native, proxy])?;
        vm.root_temp(revoke);
        reset_fn_meta(vm, revoke, "", 0, true)?;
        let id = fresh_ordinary(vm);
        let result = Value::from_object(id);
        vm.root_temp(result);
        let proxy_atom = vm.atoms.intern("proxy");
        let revoke_atom = vm.atoms.intern("revoke");
        define_data(vm, id, proxy_atom, proxy, PropertyFlags::DEFAULT)?;
        define_data(vm, id, revoke_atom, revoke, PropertyFlags::DEFAULT)?;
        Ok(result)
    })
}
/// Installs the global `Proxy` constructor and `Proxy.revocable`.
#[inline(never)]
pub fn install_proxy_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let base = vm.enter_roots();
    let proxy = ctor(vm, host, "Proxy", proxy_ctor, None);
    let _ = reset_fn_meta(vm, proxy, "Proxy", 2, false);
    method(vm, host, proxy, "revocable", proxy_revocable);
    let revoke_name = vm.atoms.intern("revoke");
    let native = vm.register_native(revoke_name, revoke_proxy_native);
    let native_atom = vm.atoms.intern("__ks_proxy_revoke_native");
    vm.declare_hidden(native_atom, native);
    let factory_atom = vm.atoms.intern("__ks_proxy_revoke_factory");
    let source = "(function(fn, p) { return function() { \
        if (new.target !== undefined) throw new TypeError('revoke is not a constructor'); \
        fn(p); }; })";
    if let Ok(factory) = vm.eval_source(source, host) {
        vm.declare_hidden(factory_atom, factory);
    }
    vm.exit_roots(base);
}
/// Implements the `Proxy` `[[Apply]]` internal method and its trap.
pub fn proxy_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    this_value: Value,
    args: &[Value],
) -> R<Value> {
    with_proxy_trap_guard(vm, |guard| {
        let (data, trap) = {
            let vm = guard.vm();
            vm.root_temp(Value::from_object(id));
            vm.root_temp(this_value);
            for &value in args {
                vm.root_temp(value);
            }
            let mut current = id;
            loop {
                let roots = vm.heap.roots.len();
                vm.root_temp(Value::from_object(current));
                vm.charge_work(1)?;
                let (_, data) = active_proxy(vm, current)?;
                vm.root_temp(data.target);
                vm.root_temp(data.handler);
                if !target_has_call(vm, data.target) {
                    return Err(type_error("proxy target is not callable"));
                }
                if let Some(trap) = get_trap(vm, host, data.handler, Atom::APPLY)? {
                    vm.root_temp(trap);
                    break (data, trap);
                }
                match data.target.as_object() {
                    Some(next) if super::reflect::is_proxy(vm, next) => {
                        current = next;
                        vm.heap.roots.truncate(roots);
                    }
                    _ => return call_function(vm, host, data.target, this_value, args),
                }
            }
        };
        let arguments = make_array_owned(guard.vm(), args.to_vec())?;
        guard.vm().root_temp(arguments);
        let trap_args = [data.target, this_value, arguments];
        call_trap(guard, host, trap, data.handler, &trap_args)
    })
}
/// Implements the `Proxy` `[[Construct]]` internal method and its trap.
pub fn proxy_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    args: &[Value],
    new_target: Value,
) -> R<Value> {
    with_proxy_trap_guard(vm, |guard| {
        let (data, trap) = {
            let vm = guard.vm();
            vm.root_temp(Value::from_object(id));
            vm.root_temp(new_target);
            for &value in args {
                vm.root_temp(value);
            }
            let mut current = id;
            let mut first = true;
            loop {
                let roots = vm.heap.roots.len();
                vm.root_temp(Value::from_object(current));
                vm.charge_work(1)?;
                let (_, data) = active_proxy(vm, current)?;
                vm.root_temp(data.target);
                vm.root_temp(data.handler);
                if first && !is_constructor_value(vm, data.target) {
                    return Err(not_constructible(vm, Value::from_object(current)));
                }
                first = false;
                if let Some(trap) = get_trap(vm, host, data.handler, Atom::CONSTRUCT)? {
                    vm.root_temp(trap);
                    break (data, trap);
                }
                match data.target.as_object() {
                    Some(next) if super::reflect::is_proxy(vm, next) => {
                        current = next;
                        vm.heap.roots.truncate(roots);
                    }
                    _ => return construct_function(vm, host, data.target, args, new_target),
                }
            }
        };
        let arguments = make_array_owned(guard.vm(), args.to_vec())?;
        guard.vm().root_temp(arguments);
        let trap_args = [data.target, arguments, new_target];
        let result = call_trap(guard, host, trap, data.handler, &trap_args)?;
        guard.vm().root_temp(result);
        if !result.is_object() {
            return Err(type_error("proxy construct trap must return an object"));
        }
        Ok(result)
    })
}
/// Implements the `Proxy` `[[Get]]` internal method and its trap.
pub fn proxy_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    receiver: Value,
) -> R<Value> {
    if let Some(outcome) = crate::vm::fast_proxy_get(vm, host, id, atom, receiver) {
        return outcome;
    }
    proxy_get_slow(vm, host, id, atom, receiver)
}
#[cold]
#[inline(never)]
fn proxy_get_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    receiver: Value,
) -> R<Value> {
    with_proxy_trap_guard(vm, |guard| {
        {
            let vm = guard.vm();
            vm.root_temp(Value::from_object(id));
            vm.root_temp(receiver);
            vm.root_atom(atom);
        }
        let (data, trap) = match hop(guard, host, id, Atom::GET)? {
            Hop::Target(target) => return object_get(guard.vm(), host, target, atom, receiver),
            Hop::Trap { data, trap } => (data, trap),
        };
        let key = atom_key(guard.vm(), atom);
        guard.vm().root_temp(key);
        let trap_args = [data.target, key, receiver];
        let result = call_trap(guard, host, trap, data.handler, &trap_args)?;
        checks::get(guard.vm(), host, data.target, atom, result)?;
        Ok(result)
    })
}
/// Implements the `Proxy` `[[Set]]` internal method and its trap.
pub fn proxy_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    value: Value,
    receiver: Value,
) -> R<bool> {
    if let Some(outcome) = crate::vm::fast_proxy_set(vm, host, id, atom, value, receiver) {
        return outcome;
    }
    proxy_set_slow(vm, host, id, atom, value, receiver)
}
#[cold]
#[inline(never)]
fn proxy_set_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    value: Value,
    receiver: Value,
) -> R<bool> {
    with_proxy_trap_guard(vm, |guard| {
        {
            let vm = guard.vm();
            vm.root_temp(Value::from_object(id));
            vm.root_temp(value);
            vm.root_temp(receiver);
            vm.root_atom(atom);
        }
        let (data, trap) = match hop(guard, host, id, Atom::SET)? {
            Hop::Target(target) => {
                return object_set(guard.vm(), host, target, atom, value, receiver);
            }
            Hop::Trap { data, trap } => (data, trap),
        };
        let key = atom_key(guard.vm(), atom);
        guard.vm().root_temp(key);
        let trap_args = [data.target, key, value, receiver];
        let result = call_trap(guard, host, trap, data.handler, &trap_args)?;
        let vm = guard.vm();
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        checks::set(vm, host, data.target, atom, value)?;
        Ok(true)
    })
}
/// Implements the `Proxy` `[[HasProperty]]` internal method and its trap.
pub fn proxy_has(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId, atom: Atom) -> R<bool> {
    crate::vm::fast_proxy_has(vm, host, id, atom)
        .unwrap_or_else(|| proxy_has_slow(vm, host, id, atom))
}
#[cold]
#[inline(never)]
fn proxy_has_slow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId, atom: Atom) -> R<bool> {
    with_proxy_trap_guard(vm, |guard| {
        {
            let vm = guard.vm();
            vm.root_temp(Value::from_object(id));
            vm.root_atom(atom);
        }
        let (data, trap) = match hop(guard, host, id, Atom::HAS)? {
            Hop::Target(target) => return object_has(guard.vm(), host, target, atom),
            Hop::Trap { data, trap } => (data, trap),
        };
        let key = atom_key(guard.vm(), atom);
        guard.vm().root_temp(key);
        let result = call_trap(guard, host, trap, data.handler, &[data.target, key])?;
        let vm = guard.vm();
        vm.root_temp(result);
        let present = to_bool(vm, result);
        checks::has(vm, host, data.target, atom, present)?;
        Ok(present)
    })
}
/// Implements the `Proxy` `[[Delete]]` internal method and its trap.
pub fn proxy_delete_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<bool> {
    crate::vm::fast_proxy_delete(vm, host, id, atom)
        .unwrap_or_else(|| proxy_delete_property_slow(vm, host, id, atom))
}
#[cold]
#[inline(never)]
fn proxy_delete_property_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<bool> {
    with_proxy_trap_guard(vm, |guard| {
        {
            let vm = guard.vm();
            vm.root_temp(Value::from_object(id));
            vm.root_atom(atom);
        }
        let (data, trap) = match hop(guard, host, id, Atom::DELETE_PROPERTY)? {
            Hop::Target(target) => return object_delete(guard.vm(), host, target, atom),
            Hop::Trap { data, trap } => (data, trap),
        };
        let key = atom_key(guard.vm(), atom);
        guard.vm().root_temp(key);
        let result = call_trap(guard, host, trap, data.handler, &[data.target, key])?;
        let vm = guard.vm();
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        checks::delete(vm, host, data.target, atom)?;
        Ok(true)
    })
}
/// Implements the `Proxy` `[[GetPrototypeOf]]` internal method and its trap.
pub fn proxy_get_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> R<Option<ObjectId>> {
    with_proxy_trap_guard(vm, |guard| {
        guard.vm().root_temp(Value::from_object(id));
        let (data, trap) = match hop(guard, host, id, Atom::GET_PROTOTYPE_OF)? {
            Hop::Target(target) => return object_get_proto(guard.vm(), host, target),
            Hop::Trap { data, trap } => (data, trap),
        };
        let result = call_trap(guard, host, trap, data.handler, &[data.target])?;
        let vm = guard.vm();
        vm.root_temp(result);
        let trap_proto = if result.is_null() {
            None
        } else {
            Some(result.as_object().ok_or_else(|| {
                type_error("'getPrototypeOf' on proxy: trap returned neither object nor null")
            })?)
        };
        if object_is_extensible(vm, host, data.target)? {
            return Ok(trap_proto);
        }
        if trap_proto != object_get_proto(vm, host, data.target)? {
            return Err(type_error(
                "'getPrototypeOf' on proxy: proxy target is non-extensible but the trap did not return its actual prototype",
            ));
        }
        Ok(trap_proto)
    })
}
/// Implements the `Proxy` `[[SetPrototypeOf]]` internal method and its trap.
pub fn proxy_set_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> R<bool> {
    with_proxy_trap_guard(vm, |guard| {
        guard.vm().root_temp(Value::from_object(id));
        if let Some(proto) = proto {
            guard.vm().root_temp(Value::from_object(proto));
        }
        let (data, trap) = match hop(guard, host, id, Atom::SET_PROTOTYPE_OF)? {
            Hop::Target(target) => return object_set_proto(guard.vm(), host, target, proto),
            Hop::Trap { data, trap } => (data, trap),
        };
        let proto_value = proto.map_or(Value::NULL, Value::from_object);
        let result = call_trap(guard, host, trap, data.handler, &[data.target, proto_value])?;
        let vm = guard.vm();
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        if object_is_extensible(vm, host, data.target)? {
            return Ok(true);
        }
        if proto != object_get_proto(vm, host, data.target)? {
            return Err(type_error(
                "'setPrototypeOf' on proxy: trap returned truish for setting a new prototype on the non-extensible proxy target",
            ));
        }
        Ok(true)
    })
}
/// Implements the `Proxy` `[[IsExtensible]]` internal method and its trap.
pub fn proxy_is_extensible(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<bool> {
    with_proxy_trap_guard(vm, |guard| {
        guard.vm().root_temp(Value::from_object(id));
        let (data, trap) = match hop(guard, host, id, Atom::IS_EXTENSIBLE)? {
            Hop::Target(target) => return object_is_extensible(guard.vm(), host, target),
            Hop::Trap { data, trap } => (data, trap),
        };
        let result = call_trap(guard, host, trap, data.handler, &[data.target])?;
        let vm = guard.vm();
        vm.root_temp(result);
        let trap_result = to_bool(vm, result);
        let target_extensible = object_is_extensible(vm, host, data.target)?;
        if trap_result != target_extensible {
            let text = if target_extensible { "true" } else { "false" };
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'isExtensible' on proxy: trap result does not reflect extensibility of proxy target (which is '",
                    text,
                    "')",
                ],
            ));
        }
        Ok(trap_result)
    })
}
/// Implements the `Proxy` `[[PreventExtensions]]` internal method and its trap.
pub fn proxy_prevent_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> R<bool> {
    with_proxy_trap_guard(vm, |guard| {
        guard.vm().root_temp(Value::from_object(id));
        let (data, trap) = match hop(guard, host, id, Atom::PREVENT_EXTENSIONS)? {
            Hop::Target(target) => return object_prevent_extensions(guard.vm(), host, target),
            Hop::Trap { data, trap } => (data, trap),
        };
        let result = call_trap(guard, host, trap, data.handler, &[data.target])?;
        let vm = guard.vm();
        vm.root_temp(result);
        let trap_result = to_bool(vm, result);
        if trap_result && object_is_extensible(vm, host, data.target)? {
            return Err(type_error(
                "'preventExtensions' on proxy: trap returned truish but the proxy target is extensible",
            ));
        }
        Ok(trap_result)
    })
}
/// Implements the `Proxy` `[[GetOwnProperty]]` internal method and its trap.
#[optimize(size)]
pub fn proxy_get_own_property_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<Option<PropDesc>> {
    with_proxy_trap_guard(vm, |guard| {
        {
            let vm = guard.vm();
            vm.root_temp(Value::from_object(id));
            vm.root_atom(atom);
        }
        let (data, trap) = match hop(guard, host, id, Atom::GET_OWN_PROPERTY_DESCRIPTOR)? {
            Hop::Target(target) => {
                return object_get_own_descriptor(guard.vm(), host, target, atom);
            }
            Hop::Trap { data, trap } => (data, trap),
        };
        let key = atom_key(guard.vm(), atom);
        guard.vm().root_temp(key);
        let result = call_trap(guard, host, trap, data.handler, &[data.target, key])?;
        let vm = guard.vm();
        vm.root_temp(result);
        let key_name = key_text(vm, atom);
        let trap_desc = if result.is_undefined() {
            None
        } else if result.is_object() {
            Some(to_property_descriptor(vm, host, result)?)
        } else {
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'getOwnPropertyDescriptor' on proxy: trap returned neither object nor undefined for property ",
                    key_name.as_str(),
                ],
            ));
        };
        let target_desc = object_get_own_descriptor(vm, host, data.target, atom)?;
        if let Some(desc) = target_desc.as_ref() {
            root_descriptor(vm, desc);
        }
        let extensible = object_is_extensible(vm, host, data.target)?;
        let Some(trap_desc) = trap_desc else {
            let Some(target_desc) = target_desc else {
                return Ok(None);
            };
            if !target_desc.configurable.unwrap_or(false) {
                return Err(error_parts(
                    ErrorKind::TypeError,
                    &[
                        "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property ",
                        key_name.as_str(),
                        " which is non-configurable in the proxy target",
                    ],
                ));
            }
            if !extensible {
                return Err(error_parts(
                    ErrorKind::TypeError,
                    &[
                        "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property ",
                        key_name.as_str(),
                        " which exists in the non-extensible proxy target",
                    ],
                ));
            }
            return Ok(None);
        };
        let full = complete_descriptor(trap_desc);
        if !is_compatible_descriptor(vm, extensible, &full, target_desc.as_ref()) {
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'getOwnPropertyDescriptor' on proxy: trap returned descriptor for property ",
                    key_name.as_str(),
                    " that is incompatible with the existing property in the proxy target",
                ],
            ));
        }
        let target_config = target_desc
            .as_ref()
            .map(|d| d.configurable.unwrap_or(false));
        if !full.configurable.unwrap_or(false) && target_config != Some(false) {
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for property ",
                    key_name.as_str(),
                    " which is either non-existent or configurable in the proxy target",
                ],
            ));
        }
        let drops_writable = !desc_is_accessor(&full) && full.writable == Some(false);
        let target_writable = target_desc
            .as_ref()
            .is_some_and(|d| !desc_is_accessor(d) && d.writable == Some(true));
        if drops_writable && target_writable && full.configurable != Some(true) {
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'getOwnPropertyDescriptor' on proxy: trap reported non-configurable and non-writable for property ",
                    key_name.as_str(),
                    " which is non-configurable, writable in the proxy target",
                ],
            ));
        }
        Ok(Some(full))
    })
}
/// Implements the `Proxy` `[[DefineOwnProperty]]` internal method and its trap.
#[optimize(size)]
pub fn proxy_define_own_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    with_proxy_trap_guard(vm, |guard| {
        {
            let vm = guard.vm();
            vm.root_temp(Value::from_object(id));
            vm.root_atom(atom);
            for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
                vm.root_temp(value);
            }
        }
        let (data, trap) = match hop(guard, host, id, Atom::DEFINE_PROPERTY)? {
            Hop::Target(target) => return object_define_own(guard.vm(), host, target, atom, desc),
            Hop::Trap { data, trap } => (data, trap),
        };
        let (key, desc_object) = {
            let vm = guard.vm();
            let key = atom_key(vm, atom);
            vm.root_temp(key);
            let desc_object = from_property_descriptor(vm, host, desc)?;
            vm.root_temp(desc_object);
            (key, desc_object)
        };
        let trap_args = [data.target, key, desc_object];
        let result = call_trap(guard, host, trap, data.handler, &trap_args)?;
        let vm = guard.vm();
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        let target_desc = object_get_own_descriptor(vm, host, data.target, atom)?;
        if let Some(desc) = target_desc.as_ref() {
            root_descriptor(vm, desc);
        }
        let extensible = object_is_extensible(vm, host, data.target)?;
        let setting_config_false = desc.configurable == Some(false);
        let key_name = key_text(vm, atom);
        let Some(target_desc) = target_desc else {
            if !extensible {
                return Err(error_parts(
                    ErrorKind::TypeError,
                    &[
                        "'defineProperty' on proxy: trap returned truish for adding property ",
                        key_name.as_str(),
                        "  to the non-extensible proxy target",
                    ],
                ));
            }
            if setting_config_false {
                return Err(error_parts(
                    ErrorKind::TypeError,
                    &[
                        "'defineProperty' on proxy: trap returned truish for defining non-configurable property ",
                        key_name.as_str(),
                        " which is either non-existent or configurable in the proxy target",
                    ],
                ));
            }
            return Ok(true);
        };
        if !is_compatible_descriptor(vm, extensible, desc, Some(&target_desc)) {
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'defineProperty' on proxy: trap returned truish for adding property ",
                    key_name.as_str(),
                    "  that is incompatible with the existing property in the proxy target",
                ],
            ));
        }
        let drops_writable = !desc_is_accessor(&target_desc)
            && target_desc.writable == Some(true)
            && desc.writable == Some(false);
        let target_configurable = target_desc.configurable.unwrap_or(false);
        if setting_config_false && target_configurable {
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'defineProperty' on proxy: trap returned truish for defining non-configurable property ",
                    key_name.as_str(),
                    " which is either non-existent or configurable in the proxy target",
                ],
            ));
        }
        if !target_configurable && drops_writable {
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'defineProperty' on proxy: trap returned truish for defining non-configurable property ",
                    key_name.as_str(),
                    " which cannot be non-writable, unless there exists a corresponding non-configurable, non-writable own property of the target object.",
                ],
            ));
        }
        Ok(true)
    })
}
fn key_position(vm: &Vm, keys: &[Value], target: Value) -> Option<usize> {
    keys.iter().position(|&key| same_value(vm, key, target))
}
/// Implements the `Proxy` `[[OwnPropertyKeys]]` internal method and its trap.
#[optimize(size)]
pub fn proxy_own_keys(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<Vec<Value>> {
    with_proxy_trap_guard(vm, |guard| {
        guard.vm().root_temp(Value::from_object(id));
        let (data, trap) = match hop(guard, host, id, Atom::OWN_KEYS)? {
            Hop::Target(target) => return object_own_keys(guard.vm(), host, target),
            Hop::Trap { data, trap } => (data, trap),
        };
        let result = call_trap(guard, host, trap, data.handler, &[data.target])?;
        let vm = guard.vm();
        vm.root_temp(result);
        if !result.is_object() {
            return Err(type_error("CreateListFromArrayLike called on non-object"));
        }
        let trap_result = create_list_from_array_like(vm, host, result, true)?;
        for &key in &trap_result {
            vm.root_temp(key);
        }
        let mut seen: FxHashSet<Atom> = FxHashSet::default();
        for &key in &trap_result {
            vm.charge_work(1)?;
            if !seen.insert(key_to_atom(vm, host, key)?) {
                return Err(type_error(
                    "'ownKeys' on proxy: trap returned duplicate entries",
                ));
            }
        }
        let extensible = object_is_extensible(vm, host, data.target)?;
        let target_keys = object_own_keys(vm, host, data.target)?;
        for &key in &target_keys {
            vm.root_temp(key);
        }
        let mut non_configurable: Vec<Value> = Vec::new();
        let mut configurable: Vec<Value> = Vec::new();
        for &key in &target_keys {
            vm.charge_work(1)?;
            let Ok(atom) = key_to_atom(vm, host, key) else {
                continue;
            };
            let Some(target_desc) = object_get_own_descriptor(vm, host, data.target, atom)? else {
                continue;
            };
            if target_desc.configurable.unwrap_or(false) {
                configurable.push(key);
            } else {
                non_configurable.push(key);
            }
        }
        if extensible && non_configurable.is_empty() {
            return Ok(trap_result);
        }
        let mut unchecked: Vec<Value> = Vec::new();
        unchecked
            .try_reserve_exact(trap_result.len())
            .map_err(|_| err(ErrorKind::RangeError, "Proxy ownKeys result is too large"))?;
        unchecked.extend_from_slice(&trap_result);
        for &key in &non_configurable {
            vm.charge_work(unchecked.len().max(1) as u64)?;
            let Some(position) = key_position(vm, &unchecked, key) else {
                let text = quoted_value(vm, key);
                return Err(error_parts(
                    ErrorKind::TypeError,
                    &[
                        "'ownKeys' on proxy: trap result did not include ",
                        text.as_str(),
                    ],
                ));
            };
            unchecked.remove(position);
        }
        if extensible {
            return Ok(trap_result);
        }
        for &key in &configurable {
            vm.charge_work(unchecked.len().max(1) as u64)?;
            let Some(position) = key_position(vm, &unchecked, key) else {
                let text = quoted_value(vm, key);
                return Err(error_parts(
                    ErrorKind::TypeError,
                    &[
                        "'ownKeys' on proxy: trap result did not include ",
                        text.as_str(),
                    ],
                ));
            };
            unchecked.remove(position);
        }
        if !unchecked.is_empty() {
            return Err(type_error(
                "'ownKeys' on proxy: trap returned extra keys but proxy target is non-extensible",
            ));
        }
        Ok(trap_result)
    })
}
#[cfg(test)]
#[path = "proxied_callback_tests.rs"]
mod proxied_callback_tests;
#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;
