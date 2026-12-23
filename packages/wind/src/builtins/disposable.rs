// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Explicit Resource Management: `SuppressedError`, `DisposableStack`, and
//! `AsyncDisposableStack`.

use crate::atom::Atom;
use crate::builtins::install::evaluate_late_builtin;
use crate::builtins::symbol::{SYMBOL_ASYNC_DISPOSE, SYMBOL_DISPOSE, SYMBOL_TO_STRING_TAG};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm, get_element, get_property, set_element};

use super::object::{add_accessor, define_data, get_global, own_entry, set_function_meta};
use super::proxy::is_callable_value;
use super::{
    FALSE, R, TRUE, alloc_proto, arg, array_get, array_len, ctor, err, fresh_object, make_array,
    sval, to_text, with_roots,
};

#[rustfmt::skip]
mod imp {
use super::*;

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const NONE: PropertyFlags = PropertyFlags::NONE;

const KEY_SYNC: &str = "__ks_disposable_sync_key";
const KEY_ASYNC: &str = "__ks_disposable_async_key";
const HELPER_DISPOSE: &str = "__ks_disposable_dispose_helper";
const HELPER_ASYNC: &str = "__ks_disposable_async_helper";
const HELPER_RESOLVE: &str = "__ks_disposable_resolve_helper";
const HELPER_REJECT: &str = "__ks_disposable_reject_helper";

/// Where the install-time intrinsics wait for the first dispose call.
const CAPTURED: &str = "\0ks_disposable_captured";

/// The intrinsics the prelude reads, as paths from the global object. They are read while the
/// realm is built, because a page can replace all of them before it disposes anything.
const INTRINSICS: [&[&str]; 5] = [
    &["Symbol"],
    &["Symbol", "dispose"],
    &["Promise"],
    &["SuppressedError"],
    &["TypeError"],
];

const DISPOSABLE_PRELUDE: &str = r#"(function(
  syncKey, SymbolCtor, disposeSymbol, PromiseCtor, SuppressedErrorCtor, TypeErrorCtor
) {
  "use strict";
  function dispose() {
    if (this === null || (typeof this !== "object" && typeof this !== "function")) {
      throw new TypeErrorCtor("DisposableStack.prototype.dispose called on incompatible receiver");
    }
    var state = this[syncKey];
    if (!state) {
      throw new TypeErrorCtor("DisposableStack.prototype.dispose called on incompatible receiver");
    }
    if (state[0]) return undefined;
    state[0] = true;
    var resources = state[1];
    var completion;
    var hasError = false;
    for (var i = resources.length - 1; i >= 0; i--) {
      var resource = resources[i];
      var method = resource[1];
      if (method === undefined) continue;
      try {
        if (resource[2]) method(resource[3]);
        else method.call(resource[0]);
      } catch (error) {
        if (hasError) completion = new SuppressedErrorCtor(error, completion);
        else { hasError = true; completion = error; }
      }
    }
    if (hasError) throw completion;
    return undefined;
  }
  function disposeAsync(resources) {
    return new PromiseCtor(function (resolve, reject) {
      var completion;
      var hasError = false;
      function record(error) {
        if (hasError) completion = new SuppressedErrorCtor(error, completion);
        else { hasError = true; completion = error; }
      }
      function finish() {
        if (hasError) reject(completion);
        else resolve(undefined);
      }
      function step(index) {
        while (index >= 0) {
          var resource = resources[index];
          var method = resource[1];
          index = index - 1;
          var syncMethod = !resource[2] && resource[4] === disposeSymbol;
          var result;
          if (method === undefined) {
            result = undefined;
          } else {
            try {
              if (resource[2]) result = method(resource[3]);
              else result = method.call(resource[0]);
            } catch (error) {
              record(error);
              if (!syncMethod) continue;
              PromiseCtor.resolve(undefined).then(function () { step(index); });
              return;
            }
            if (syncMethod) result = undefined;
          }
          PromiseCtor.resolve(result).then(function () { step(index); }, function (error) {
            record(error);
            step(index);
          });
          return;
        }
        finish();
      }
      step(resources.length - 1);
    });
  }
  function resolveUndefined() { return PromiseCtor.resolve(undefined); }
  function rejectType(message) { return PromiseCtor.reject(new TypeErrorCtor(message)); }
  return [dispose, disposeAsync, resolveUndefined, rejectType];
})"#;

fn atom(vm: &mut Vm, name: &str) -> Atom { vm.atoms.intern(name) }

fn hidden_key(vm: &mut Vm, global: &str) -> R<Atom> {
    let name = atom(vm, global);
    let symbol = vm.global_binding(name).and_then(|binding| binding.value.as_symbol())
        .ok_or_else(|| err(ErrorKind::InternalError, "disposable state key is missing"))?;
    Ok(Atom::from_symbol(symbol))
}

fn hidden_fn(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: &str) -> R<Value> {
    let name = atom(vm, global);
    if let Some(binding) = vm.global_binding(name) {
        return Ok(binding.value);
    }
    ensure_prelude(vm, host)?;
    vm.global_binding(name).map(|binding| binding.value)
        .ok_or_else(|| err(ErrorKind::InternalError, "disposable helper is missing"))
}

fn define_method(vm: &mut Vm, target: ObjectId, key: Atom, name: &str, func: NativeFnPtr, length: u32) -> Value {
    let native = vm.register_native(key, func);
    if let Some(id) = native.as_object() {
        let mut header = vm.heap.header(id);
        header.flags = (header.flags & !crate::heap::FLAG_CTOR)
            | crate::builtins::FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(id, &header);
    }
    set_function_meta(vm, native, name, length);
    let _ = define_data(vm, target, key, native, HIDDEN);
    native
}

/// Creates a symbol that page code cannot name.
fn hidden_symbol(vm: &mut Vm, description: &str) -> Value {
    let description = vm.heap.strings.intern_str(description);
    Value::from_symbol(vm.heap.alloc_symbol(Some(description), false))
}

/// Collects the arguments of the prelude into one array, which keeps them alive.
fn capture(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, sync_key: Value) -> R<Value> {
    let mut values = Vec::with_capacity(INTRINSICS.len() + 1);
    vm.root_temp(sync_key);
    values.push(sync_key);
    for path in INTRINSICS {
        let global = atom(vm, path[0]);
        let mut value = vm
            .global_binding(global)
            .map_or(Value::UNDEFINED, |binding| binding.value);
        for name in &path[1..] {
            let key = atom(vm, name);
            value = get_property(vm, host, value, key)?;
        }
        debug_assert!(!value.is_undefined(), "{path:?} is not installed yet");
        vm.root_temp(value);
        values.push(value);
    }
    make_array(vm, &values)
}

/// The prelude is long and few pages dispose anything, so the first dispose compiles it.
fn ensure_prelude(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
    let dispose_atom = atom(vm, HELPER_DISPOSE);
    if vm.global_binding(dispose_atom).is_some() {
        return Ok(());
    }
    with_roots(vm, |vm| {
        let captured_atom = atom(vm, CAPTURED);
        let captured = vm
            .global_binding(captured_atom)
            .and_then(|binding| binding.value.as_object())
            .ok_or_else(|| err(ErrorKind::InternalError, "DisposableStack is not installed"))?;
        let values: Vec<Value> = (0..array_len(vm, captured))
            .map(|index| array_get(vm, captured, index))
            .collect();
        let factory = evaluate_late_builtin(vm, host, DISPOSABLE_PRELUDE)?;
        vm.root_temp(factory);
        let result = vm.call_value(factory, Value::UNDEFINED, &values, host)?;
        vm.root_temp(result);
        let dispose = get_element(vm, host, result, Value::from_i32(0))?;
        vm.root_temp(dispose);
        let dispose_async = get_element(vm, host, result, Value::from_i32(1))?;
        vm.root_temp(dispose_async);
        let resolve = get_element(vm, host, result, Value::from_i32(2))?;
        vm.root_temp(resolve);
        let reject = get_element(vm, host, result, Value::from_i32(3))?;
        vm.root_temp(reject);
        for (name, value) in [
            (HELPER_DISPOSE, dispose),
            (HELPER_ASYNC, dispose_async),
            (HELPER_RESOLVE, resolve),
            (HELPER_REJECT, reject),
        ] {
            let atom = atom(vm, name);
            vm.declare_global(atom, value, true);
        }
        Ok(())
    })
}

fn sync_dispose_entry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &arg in args {
            vm.root_temp(arg);
        }
        let dispose = hidden_fn(vm, host, HELPER_DISPOSE)?;
        vm.root_temp(dispose);
        vm.call_value(dispose, this, args, host)
    })
}

fn async_dispose_entry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &arg in args {
            vm.root_temp(arg);
        }
        ensure_prelude(vm, host)?;
        async_dispose_async(vm, host, this, args)
    })
}

fn intrinsic_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> R<Option<ObjectId>> {
    let Some(ctor) = get_global(vm, name) else { return Ok(None); };
    let proto_atom = atom(vm, "prototype");
    Ok(get_property(vm, host, ctor, proto_atom)?.as_object())
}

fn ctor_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callee: Value, name: &str) -> R<ObjectId> {
    let proto_atom = atom(vm, "prototype");
    if let Some(id) = callee.as_object()
        && vm.heap.kind_of(id) == ObjectKind::NativeFn
        && let Some(proto) = get_property(vm, host, callee, proto_atom)?.as_object()
    {
        return Ok(proto);
    }
    intrinsic_proto(vm, host, name)?.or(vm.intrinsics.object_proto)
        .ok_or_else(|| err(ErrorKind::InternalError, "missing intrinsic prototype"))
}

fn state_slot(vm: &mut Vm, this: Value, key_global: &str) -> R<Option<ObjectId>> {
    let Some(id) = this.as_object() else { return Ok(None); };
    let key = hidden_key(vm, key_global)?;
    Ok(own_entry(vm, id, key).and_then(|entry| entry.value.as_object()))
}

fn attach_state(vm: &mut Vm, object: ObjectId, key_global: &str) -> R<ObjectId> {
    with_roots(vm, |vm| {
        let resources = make_array(vm, &[])?;
        vm.root_temp(resources);
        let state = make_array(vm, &[FALSE, resources])?;
        vm.root_temp(state);
        let key = hidden_key(vm, key_global)?;
        let _ = define_data(vm, object, key, state, NONE)?;
        state.as_object().ok_or_else(|| err(ErrorKind::InternalError, "invalid disposable state"))
    })
}

fn require_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, key_global: &str, ctor_name: &str) -> R<ObjectId> {
    if let Some(state) = state_slot(vm, this, key_global)? { return Ok(state); }
    let Some(id) = this.as_object() else {
        let message = format!("{ctor_name} method called on incompatible receiver");
        return Err(err(ErrorKind::TypeError, &message));
    };
    if id != vm.global_object.unwrap_or(id)
        && let Some(proto) = intrinsic_proto(vm, host, ctor_name)?
        && id != proto
    {
        let mut current = id;
        while let Some(next) = vm.heap.header(current).proto {
            if next == proto { return attach_state(vm, id, key_global); }
            current = next;
        }
    }
    let message = format!("{ctor_name} method called on incompatible receiver");
    Err(err(ErrorKind::TypeError, &message))
}

fn disposed_flag(vm: &mut Vm, state: ObjectId) -> bool {
    array_get(vm, state, 0).as_bool().unwrap_or(false)
}

fn resources_of(vm: &mut Vm, state: ObjectId) -> R<ObjectId> {
    array_get(vm, state, 1).as_object()
        .ok_or_else(|| err(ErrorKind::InternalError, "invalid disposable resource list"))
}

fn mark_disposed(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, state: ObjectId) -> R<()> {
    with_roots(vm, |vm| {
        let value = Value::from_object(state);
        vm.root_temp(value);
        let _ = set_element(vm, host, value, Value::from_i32(0), TRUE, false)?;
        Ok(())
    })
}

struct Resource {
    receiver: Value,
    method: Value,
    adopted: bool,
    value: Value,
    key: Value,
}

fn push_resource(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, resources: ObjectId, resource: Resource) -> R<()> {
    with_roots(vm, |vm| {
        let Resource { receiver, method, adopted, value, key } = resource;
        for item in [receiver, method, value, key] { vm.root_temp(item); }
        let flag = if adopted { TRUE } else { FALSE };
        let record = make_array(vm, &[receiver, method, flag, value, key])?;
        vm.root_temp(record);
        let target = Value::from_object(resources);
        vm.root_temp(target);
        let index = array_len(vm, resources);
        let _ = set_element(vm, host, target, Value::from_i32(index as i32), record, false)?;
        Ok(())
    })
}

fn get_method(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, symbol: SymbolId) -> R<Option<Value>> {
    let method = get_property(vm, host, value, Atom::from_symbol(symbol))?;
    if method.is_nullish() { return Ok(None); }
    if !is_callable_value(vm, method) {
        return Err(err(ErrorKind::TypeError, "dispose method is not callable"));
    }
    Ok(Some(method))
}

fn alloc_stack(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, key_global: &str, ctor_name: &str) -> R<Value> {
    with_roots(vm, |vm| {
        if let Some(id) = this.as_object() {
            if vm.heap.kind_of(id) == ObjectKind::NativeFn {
                let proto = ctor_proto(vm, host, this, ctor_name)?;
                let object = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, Some(proto));
                let value = Value::from_object(object);
                vm.root_temp(value);
                attach_state(vm, object, key_global)?;
                return Ok(value);
            }
            if vm.global_object != Some(id) {
                vm.root_temp(this);
                if state_slot(vm, this, key_global)?.is_none() {
                    attach_state(vm, id, key_global)?;
                }
                return Ok(this);
            }
        }
        let message = format!("{ctor_name} requires 'new'");
        Err(err(ErrorKind::TypeError, &message))
    })
}

fn sync_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    alloc_stack(vm, host, this, KEY_SYNC, "DisposableStack")
}

fn async_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    alloc_stack(vm, host, this, KEY_ASYNC, "AsyncDisposableStack")
}

fn disposed_getter(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, key: &str, name: &str) -> R<Value> {
    let state = require_state(vm, host, this, key, name)?;
    Ok(if disposed_flag(vm, state) { TRUE } else { FALSE })
}

fn sync_disposed(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    disposed_getter(vm, host, this, KEY_SYNC, "DisposableStack")
}

fn async_disposed(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    disposed_getter(vm, host, this, KEY_ASYNC, "AsyncDisposableStack")
}

fn sync_use(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let state = require_state(vm, host, this, KEY_SYNC, "DisposableStack")?;
        if disposed_flag(vm, state) {
            return Err(err(ErrorKind::ReferenceError, "DisposableStack is disposed"));
        }
        let value = arg(args, 0);
        vm.root_temp(value);
        if value.is_nullish() { return Ok(value); }
        if value.as_object().is_none() {
            return Err(err(ErrorKind::TypeError, "DisposableStack value is not an object"));
        }
        let Some(method) = get_method(vm, host, value, SYMBOL_DISPOSE)? else {
            return Err(err(ErrorKind::TypeError, "value has no [Symbol.dispose] method"));
        };
        vm.root_temp(method);
        let resources = resources_of(vm, state)?;
        push_resource(vm, host, resources, Resource {
            receiver: value, method, adopted: false, value: Value::UNDEFINED, key: Value::from_symbol(SYMBOL_DISPOSE),
        })?;
        Ok(value)
    })
}

fn async_use(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let state = require_state(vm, host, this, KEY_ASYNC, "AsyncDisposableStack")?;
        if disposed_flag(vm, state) {
            return Err(err(ErrorKind::ReferenceError, "AsyncDisposableStack is disposed"));
        }
        let value = arg(args, 0);
        vm.root_temp(value);
        let resources = resources_of(vm, state)?;
        if value.is_nullish() {
            push_resource(vm, host, resources, Resource {
                receiver: Value::UNDEFINED, method: Value::UNDEFINED, adopted: false,
                value: Value::UNDEFINED, key: Value::UNDEFINED,
            })?;
            return Ok(value);
        }
        if value.as_object().is_none() {
            return Err(err(ErrorKind::TypeError, "AsyncDisposableStack value is not an object"));
        }
        let mut chosen = SYMBOL_ASYNC_DISPOSE;
        let mut method = get_method(vm, host, value, SYMBOL_ASYNC_DISPOSE)?;
        if method.is_none() {
            chosen = SYMBOL_DISPOSE;
            method = get_method(vm, host, value, SYMBOL_DISPOSE)?;
        }
        let Some(method) = method else {
            return Err(err(ErrorKind::TypeError, "value has no dispose method"));
        };
        vm.root_temp(method);
        push_resource(vm, host, resources, Resource {
            receiver: value, method, adopted: false, value: Value::UNDEFINED, key: Value::from_symbol(chosen),
        })?;
        Ok(value)
    })
}

fn adopt_common(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], key: &str, ctor: &str, label: &str) -> R<Value> {
    with_roots(vm, |vm| {
        let state = require_state(vm, host, this, key, ctor)?;
        if disposed_flag(vm, state) { return Err(err(ErrorKind::ReferenceError, label)); }
        let value = arg(args, 0);
        let on_dispose = arg(args, 1);
        vm.root_temp(value);
        vm.root_temp(on_dispose);
        if !is_callable_value(vm, on_dispose) {
            return Err(err(ErrorKind::TypeError, "onDispose is not callable"));
        }
        let resources = resources_of(vm, state)?;
        push_resource(vm, host, resources, Resource {
            receiver: Value::UNDEFINED, method: on_dispose, adopted: true, value, key: Value::UNDEFINED,
        })?;
        Ok(value)
    })
}

fn sync_adopt(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    adopt_common(vm, host, this, args, KEY_SYNC, "DisposableStack", "DisposableStack is disposed")
}

fn async_adopt(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    adopt_common(vm, host, this, args, KEY_ASYNC, "AsyncDisposableStack", "AsyncDisposableStack is disposed")
}

fn defer_common(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], key: &str, ctor: &str, label: &str) -> R<Value> {
    with_roots(vm, |vm| {
        let state = require_state(vm, host, this, key, ctor)?;
        if disposed_flag(vm, state) { return Err(err(ErrorKind::ReferenceError, label)); }
        let on_dispose = arg(args, 0);
        vm.root_temp(on_dispose);
        if !is_callable_value(vm, on_dispose) {
            return Err(err(ErrorKind::TypeError, "onDispose is not callable"));
        }
        let resources = resources_of(vm, state)?;
        push_resource(vm, host, resources, Resource {
            receiver: Value::UNDEFINED, method: on_dispose, adopted: false,
            value: Value::UNDEFINED, key: Value::UNDEFINED,
        })?;
        Ok(Value::UNDEFINED)
    })
}

fn sync_defer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    defer_common(vm, host, this, args, KEY_SYNC, "DisposableStack", "DisposableStack is disposed")
}

fn async_defer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    defer_common(vm, host, this, args, KEY_ASYNC, "AsyncDisposableStack", "AsyncDisposableStack is disposed")
}

fn move_common(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, key: &str, ctor: &str) -> R<Value> {
    with_roots(vm, |vm| {
        let state = require_state(vm, host, this, key, ctor)?;
        if disposed_flag(vm, state) {
            let message = format!("{ctor} is disposed");
            return Err(err(ErrorKind::ReferenceError, &message));
        }
        vm.root_temp(Value::from_object(state));
        let old_resources = resources_of(vm, state)?;
        let old_resources_val = Value::from_object(old_resources);
        vm.root_temp(old_resources_val);
        let fresh_resources = make_array(vm, &[])?;
        vm.root_temp(fresh_resources);
        let proto = intrinsic_proto(vm, host, ctor)?.or(vm.intrinsics.object_proto)
            .ok_or_else(|| err(ErrorKind::InternalError, "missing intrinsic prototype"))?;
        let object = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, Some(proto));
        let new_stack = Value::from_object(object);
        vm.root_temp(new_stack);
        let new_state = make_array(vm, &[FALSE, old_resources_val])?;
        vm.root_temp(new_state);
        let hidden = hidden_key(vm, key)?;
        let _ = define_data(vm, object, hidden, new_state, NONE)?;
        let old_state_val = Value::from_object(state);
        vm.root_temp(old_state_val);
        let _ = set_element(vm, host, old_state_val, Value::from_i32(0), TRUE, false)?;
        let _ = set_element(vm, host, old_state_val, Value::from_i32(1), fresh_resources, false)?;
        Ok(new_stack)
    })
}

fn sync_move(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    move_common(vm, host, this, KEY_SYNC, "DisposableStack")
}

fn async_move(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    move_common(vm, host, this, KEY_ASYNC, "AsyncDisposableStack")
}

fn async_dispose_async(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let state = match require_state(vm, host, this, KEY_ASYNC, "AsyncDisposableStack") {
            Ok(state) => state,
            Err(_) => {
                let helper = hidden_fn(vm, host, HELPER_REJECT)?;
                let message = sval(vm, "AsyncDisposableStack.prototype.disposeAsync called on incompatible receiver");
                vm.root_temp(message);
                return vm.call_value(helper, Value::UNDEFINED, &[message], host);
            }
        };
        vm.root_temp(Value::from_object(state));
        if disposed_flag(vm, state) {
            let helper = hidden_fn(vm, host, HELPER_RESOLVE)?;
            return vm.call_value(helper, Value::UNDEFINED, &[], host);
        }
        mark_disposed(vm, host, state)?;
        let resources = resources_of(vm, state)?;
        let resources_val = Value::from_object(resources);
        vm.root_temp(resources_val);
        let helper = hidden_fn(vm, host, HELPER_ASYNC)?;
        vm.call_value(helper, Value::UNDEFINED, &[resources_val], host)
    })
}

fn suppressed_error_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let error = arg(args, 0);
        let suppressed = arg(args, 1);
        let message = arg(args, 2);
        vm.root_temp(error);
        vm.root_temp(suppressed);
        vm.root_temp(message);
        let constructing = crate::builtins::number::is_construct_call(vm, this, suppressed_error_ctor);
        let class = if constructing { this } else { Value::UNDEFINED };
        let proto = ctor_proto(vm, host, class, "SuppressedError")?;
        let object = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class2, ShapeId::EMPTY, Some(proto));
        let value = Value::from_object(object);
        vm.root_temp(value);
        crate::builtins::error::stack::capture(vm, object);
        let message_text = if message.is_undefined() { None } else { Some(to_text(vm, host, message)?) };
        if let Some(text) = &message_text {
            let message_value = sval(vm, text);
            vm.root_temp(message_value);
            let key = atom(vm, "message");
            let _ = define_data(vm, object, key, message_value, HIDDEN)?;
            if let Some(text) = message_value.as_string() {
                crate::builtins::error::stack::set_message(vm, object, text);
            }
        }
        let key = atom(vm, "error");
        let _ = define_data(vm, object, key, error, HIDDEN)?;
        let key = atom(vm, "suppressed");
        let _ = define_data(vm, object, key, suppressed, HIDDEN)?;
        Ok(value)
    })
}

fn install_suppressed_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(object_proto) = vm.intrinsics.object_proto else { return; };
    let error_proto = vm.intrinsics.error_proto.unwrap_or(object_proto);
    let proto = alloc_proto(vm, Some(error_proto));
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
    let ctor_value = ctor(vm, host, "SuppressedError", suppressed_error_ctor, None);
    vm.root_temp(ctor_value);
    if let Some(ctor_id) = ctor_value.as_object() {
        let proto_atom = atom(vm, "prototype");
        let _ = define_data(vm, ctor_id, proto_atom, proto_value, NONE);
        if let Some(error_ctor) = get_global(vm, "Error").and_then(|value| value.as_object()) {
            let mut header = vm.heap.header(ctor_id);
            header.proto = Some(error_ctor);
            vm.heap.set_header(ctor_id, &header);
        }
    }
    let ctor_atom = atom(vm, "constructor");
    let _ = define_data(vm, proto, ctor_atom, ctor_value, HIDDEN);
    let name = sval(vm, "SuppressedError");
    vm.root_temp(name);
    let name_atom = atom(vm, "name");
    let _ = define_data(vm, proto, name_atom, name, HIDDEN);
    let message = sval(vm, "");
    vm.root_temp(message);
    let message_atom = atom(vm, "message");
    let _ = define_data(vm, proto, message_atom, message, HIDDEN);
}

fn install_stack(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, sync: bool) {
    let Some(object_proto) = vm.intrinsics.object_proto else { return; };
    let proto = alloc_proto(vm, Some(object_proto));
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
    let name = if sync { "DisposableStack" } else { "AsyncDisposableStack" };
    let ctor_func: NativeFnPtr = if sync { sync_ctor } else { async_ctor };
    let ctor_value = ctor(vm, host, name, ctor_func, None);
    vm.root_temp(ctor_value);
    if let Some(ctor_id) = ctor_value.as_object() {
        let proto_atom = atom(vm, "prototype");
        let _ = define_data(vm, ctor_id, proto_atom, proto_value, NONE);
    }
    let ctor_atom = atom(vm, "constructor");
    let _ = define_data(vm, proto, ctor_atom, ctor_value, HIDDEN);
    if sync {
        let use_atom = atom(vm, "use");
        define_method(vm, proto, use_atom, "use", sync_use, 1);
        let adopt_atom = atom(vm, "adopt");
        define_method(vm, proto, adopt_atom, "adopt", sync_adopt, 2);
        let defer_atom = atom(vm, "defer");
        define_method(vm, proto, defer_atom, "defer", sync_defer, 1);
        let move_atom = atom(vm, "move");
        define_method(vm, proto, move_atom, "move", sync_move, 0);
        let dispose_atom = atom(vm, "dispose");
        let dispose = define_method(vm, proto, dispose_atom, "dispose", sync_dispose_entry, 0);
        let _ = define_data(vm, proto, Atom::from_symbol(SYMBOL_DISPOSE), dispose, HIDDEN);
        add_accessor(vm, proto_value, "disposed", Some(sync_disposed), None);
    } else {
        let use_atom = atom(vm, "use");
        define_method(vm, proto, use_atom, "use", async_use, 1);
        let adopt_atom = atom(vm, "adopt");
        define_method(vm, proto, adopt_atom, "adopt", async_adopt, 2);
        let defer_atom = atom(vm, "defer");
        define_method(vm, proto, defer_atom, "defer", async_defer, 1);
        let move_atom = atom(vm, "move");
        define_method(vm, proto, move_atom, "move", async_move, 0);
        let dispose_atom = atom(vm, "disposeAsync");
        let dispose = define_method(vm, proto, dispose_atom, "disposeAsync", async_dispose_entry, 0);
        let _ = define_data(vm, proto, Atom::from_symbol(SYMBOL_ASYNC_DISPOSE), dispose, HIDDEN);
        add_accessor(vm, proto_value, "disposed", Some(async_disposed), None);
    }
    let tag = sval(vm, name);
    vm.root_temp(tag);
    let _ = define_data(vm, proto, Atom::from_symbol(SYMBOL_TO_STRING_TAG), tag, PropertyFlags::CONFIGURABLE);
}

/// Installs `SuppressedError`, `DisposableStack`, and `AsyncDisposableStack`.
pub(crate) fn install_disposable_builtins(vm: &mut Vm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    install_suppressed_error(vm, &mut host);
    let sync_key = hidden_symbol(vm, "ks.DisposableStack.state");
    vm.root_temp(sync_key);
    let async_key = hidden_symbol(vm, "ks.AsyncDisposableStack.state");
    vm.root_temp(async_key);
    let sync_atom = atom(vm, KEY_SYNC);
    let async_atom = atom(vm, KEY_ASYNC);
    vm.declare_global(sync_atom, sync_key, true);
    vm.declare_global(async_atom, async_key, true);
    let captured = capture(vm, &mut host, sync_key).expect("disposable intrinsics");
    let captured_atom = atom(vm, CAPTURED);
    vm.declare_hidden(captured_atom, captured);
    install_stack(vm, &mut host, true);
    install_stack(vm, &mut host, false);
    vm.heap.shapes.bump_all_proto_epochs();
    vm.exit_roots(base);
}
}

pub(crate) use imp::install_disposable_builtins;

#[cfg(test)]
mod tests {
    use crate::Engine;

    fn eval(source: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        super::install_disposable_builtins(&mut engine.realm_mut().vm);
        engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn eval_settled(setup: &str, query: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        super::install_disposable_builtins(&mut engine.realm_mut().vm);
        engine.eval_script(setup).expect("setup");
        engine.eval_script(query).expect("query")
    }

    #[test]
    fn async_dispose_awaits_once_per_resource_and_discards_sync_results() {
        let null_setup = r#"var seq = [];
            var s = new AsyncDisposableStack();
            s.use(null);
            Promise.all([
              Promise.resolve().then(function(){return 0;}).then(function(){seq.push('job 1');}),
              s.disposeAsync().then(function(){seq.push('dispose');}),
              Promise.resolve().then(function(){return 0;}).then(function(){seq.push('job 2');})
            ]);
            "ok";"#;
        let undefined_setup = null_setup.replace("s.use(null);", "s.use(undefined);");
        let empty_setup = r#"var seq = [];
            var s = new AsyncDisposableStack();
            Promise.all([
              Promise.resolve().then(function(){seq.push('job 1');}),
              s.disposeAsync().then(function(){seq.push('dispose');}),
              Promise.resolve().then(function(){seq.push('job 2');})
            ]);
            "ok";"#;
        let never_setup = r#"var values = [];
            var never = Promise.withResolvers().promise;
            var s = new AsyncDisposableStack();
            s.use({[Symbol.dispose]() { return never; }});
            s.disposeAsync().then(function(){ values.push(42); });
            async function g() {
              await using x = {[Symbol.dispose]: function(){ return never; }};
              values.push(43);
            }
            g();
            "ok";"#;
        let sync_setup = r#"var log = [];
            var chain = Promise.resolve(0);
            chain = chain.then(function(){log.push('t1');}).then(function(){log.push('t2');}).then(function(){log.push('t3');}).then(function(){log.push('t4');}).then(function(){log.push('t5');});
            var s = new AsyncDisposableStack();
            s.use({[Symbol.dispose](){ log.push('d1'); }});
            s.use({[Symbol.dispose](){ log.push('d2'); }});
            s.use({[Symbol.dispose](){ log.push('d3'); }});
            s.disposeAsync().then(function(){log.push('dispose');}, function(){log.push('reject');});
            "ok";"#;
        let reject_setup = r#"var log = [];
            var chain = Promise.resolve(0);
            chain = chain.then(function(){log.push('t1');}).then(function(){log.push('t2');}).then(function(){log.push('t3');}).then(function(){log.push('t4');}).then(function(){log.push('t5');});
            var s = new AsyncDisposableStack();
            s.use({[Symbol.asyncDispose](){ log.push('d1'); }});
            s.use({[Symbol.asyncDispose](){ log.push('d2'); return Promise.reject(new Error('x')); }});
            s.disposeAsync().then(function(){log.push('dispose');}, function(){log.push('reject');});
            "ok";"#;
        let resolve_setup = reject_setup.replace(
            "return Promise.reject(new Error('x'));",
            "return Promise.resolve();",
        );
        let defer_setup = r#"var log = [];
            var chain = Promise.resolve(0);
            chain = chain.then(function(){log.push('t1');}).then(function(){log.push('t2');}).then(function(){log.push('t3');}).then(function(){log.push('t4');}).then(function(){log.push('t5');});
            var s = new AsyncDisposableStack();
            s.defer(function(){ log.push('d'); throw new Error('x'); });
            s.disposeAsync().then(function(){log.push('dispose');}, function(){log.push('reject');});
            "ok";"#;
        let check = |setup: &str, query: &str, expected: &str| {
            assert_eq!(eval_settled(setup, query), expected, "{setup}");
        };
        check(null_setup, "seq.join(',')", "job 1,dispose,job 2");
        check(&undefined_setup, "seq.join(',')", "job 1,dispose,job 2");
        check(empty_setup, "seq.join(',')", "job 1,dispose,job 2");
        check(never_setup, "values.join(',')", "43,42");
        check(
            sync_setup,
            "log.join(',')",
            "d3,t1,d2,t2,d1,t3,t4,dispose,t5",
        );
        check(reject_setup, "log.join(',')", "d2,t1,d1,t2,t3,reject,t4,t5");
        check(
            &resolve_setup,
            "log.join(',')",
            "d2,t1,d1,t2,t3,dispose,t4,t5",
        );
        check(defer_setup, "log.join(',')", "d,t1,reject,t2,t3,t4,t5");
    }

    #[test]
    fn disposable_stack_lifo_and_idempotent_dispose() {
        let source = "var log = []; var s = new DisposableStack(); \
            var r = {}; r[Symbol.dispose] = function () { log.push('u'); }; \
            s.defer(function () { log.push(1); }); \
            s.adopt('v', function (v) { log.push(v); }); \
            s.use(r); var a = s.dispose(); var b = s.dispose(); \
            [typeof a, typeof b, log.join(','), s.disposed].join('|')";
        assert_eq!(eval(source), "undefined|undefined|u,v,1|true");
    }

    #[test]
    fn disposable_stack_move_and_disposed_reference_error() {
        let source = "var s = new DisposableStack(); var m = s.move(); \
            var was = m.disposed; m.dispose(); var name = ''; \
            try { m.use(null); } catch (e) { name = e.name; } \
            [s.disposed, was, m.disposed, name].join('|')";
        assert_eq!(eval(source), "true|false|true|ReferenceError");
    }

    #[test]
    fn suppressed_error_chains_disposal_failures() {
        let source = "var e1 = new Error('a'); var e2 = new Error('b'); \
            var e3 = new Error('c'); var s = new DisposableStack(); \
            s.defer(function () { throw e1; }); \
            s.defer(function () { throw e2; }); \
            s.defer(function () { throw e3; }); var caught = null; \
            try { s.dispose(); } catch (e) { caught = e; } \
            [caught instanceof SuppressedError, caught.error === e1, \
             caught.suppressed.error === e2, caught.suppressed.suppressed === e3, \
             caught.message === ''].join('|')";
        assert_eq!(eval(source), "true|true|true|true|true");
    }

    #[test]
    fn suppressed_error_shape_and_descriptors() {
        let source = "var e = new SuppressedError(1, 2, 'm'); \
            var d = Object.getOwnPropertyDescriptor(e, 'error'); \
            [e instanceof Error, e instanceof SuppressedError, e.name, \
             e.message, e.error, e.suppressed, d.enumerable, d.writable, \
             d.configurable, Object.getPrototypeOf(SuppressedError) === Error].join('|')";
        assert_eq!(
            eval(source),
            "true|true|SuppressedError|m|1|2|false|true|true|true"
        );
    }

    #[test]
    fn suppressed_error_has_own_stack_accessor() {
        let source = "var e = new SuppressedError(1, 2, 'm'); \
            var own = Object.prototype.hasOwnProperty.call(e, 'stack'); \
            [own, e.stack, Object.getOwnPropertyNames(e).join(',')].join('|')";
        assert_eq!(
            eval(source),
            "true|SuppressedError: m|stack,message,error,suppressed"
        );
    }

    #[test]
    fn dispose_reads_method_once_and_is_not_a_constructor() {
        let source = "var count = 0; var r = { get [Symbol.dispose]() { count++; return function () {}; } }; \
            var s = new DisposableStack(); s.use(r); s.dispose(); \
            var constructible = true; \
            try { Reflect.construct(function () {}, [], DisposableStack.prototype.dispose); } \
            catch (e) { constructible = false; } \
            [count, constructible].join('|')";
        assert_eq!(eval(source), "1|false");
    }

    #[test]
    fn the_first_dispose_uses_the_intrinsics_of_the_fresh_realm() {
        let setup = r#"
            var RealPromise = Promise;
            var RealSuppressed = SuppressedError;
            var RealTypeError = TypeError;
            var log = [];
            var s = new DisposableStack();
            s.defer(function () { throw new RealTypeError('a'); });
            s.defer(function () { throw new RealTypeError('b'); });
            globalThis.Promise = { resolve: function () { throw new Error('page Promise'); },
                                  reject: function () { throw new Error('page Promise'); } };
            globalThis.SuppressedError = function () { throw new Error('page SuppressedError'); };
            globalThis.TypeError = function () { throw new Error('page TypeError'); };
            globalThis.Symbol = { dispose: 'page' };
            var caught = null;
            try { s.dispose(); } catch (e) { caught = e; }
            var chain = caught instanceof RealSuppressed && caught.error instanceof RealTypeError
                && caught.suppressed instanceof RealTypeError;
            var a = new AsyncDisposableStack();
            a.defer(function () { log.push('d'); });
            var result = 'pending';
            a.disposeAsync().then(function () { result = 'ok'; },
                function (e) { result = 'rejected ' + e; });
            [chain, s.disposed, a.disposed].join('|');
        "#;
        let mut engine = Engine::new().expect("engine");
        super::install_disposable_builtins(&mut engine.realm_mut().vm);
        let sync = engine.eval_script(setup).expect("setup");
        assert_eq!(sync, "true|true|true");
        let async_result = engine
            .eval_script("[log.join(','), result].join('|')")
            .expect("async result");
        assert_eq!(async_result, "d|ok");
    }

    #[test]
    fn async_disposable_stack_basics() {
        let mut engine = Engine::new().expect("engine");
        super::install_disposable_builtins(&mut engine.realm_mut().vm);
        let setup = "var log = []; var a = new AsyncDisposableStack(); \
            var r1 = {}; r1[Symbol.asyncDispose] = function () { log.push('a'); }; \
            var r2 = {}; r2[Symbol.dispose] = function () { log.push('s'); }; \
            a.use(r1); a.use(r2); a.adopt('v', function (v) { log.push(v); }); \
            a.defer(function () { log.push('d'); }); var p = a.disposeAsync(); \
            var isPromise = Object.getPrototypeOf(p) === Promise.prototype; \
            var disposedNow = a.disposed;";
        engine.eval_script(setup).expect("setup");
        let result = engine
            .eval_script("[isPromise, disposedNow, log.join(','), Object.prototype.toString.call(a)].join('|')")
            .expect("result");
        assert_eq!(result, "true|true|d,v,s,a|[object AsyncDisposableStack]");
    }
}
