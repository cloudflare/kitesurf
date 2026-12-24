// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The `Proxy` internal methods: trap dispatch and the invariants each answer must satisfy.

use super::checks;
use super::super::reflect::{
    atom_key, complete_descriptor, desc_is_accessor, object_define_own, object_delete, object_get,
    object_get_own_descriptor, object_get_proto, object_has, object_is_extensible, object_own_keys,
    object_prevent_extensions, object_set, object_set_proto,
};
use super::{
    call_function, call_trap, construct_function, create_list_from_array_like,
    from_property_descriptor, is_callable_value, is_compatible_descriptor, is_constructor_value,
    key_text, key_to_atom, quoted_value, same_value, to_property_descriptor, type_error,
};
use crate::atom::Atom;
use crate::builtins::{R, make_array_owned, to_bool, with_roots};
use crate::error::{ErrorKind, error_parts, error_wrap};
use crate::heap::ProxyData;
use crate::host::{HostHooks, PropDesc};
use crate::value::{ObjectId, Value};
use crate::vm::Vm;
use crate::vm::call_text::not_constructible;

#[optimize(size)]
fn active_proxy(vm: &Vm, id: ObjectId) -> R<ProxyData> {
    let header = vm.heap.header(id);
    let Some(data) = vm.heap.proxies.get_raw(header.payload as u32).copied() else {
        return Err(type_error("invalid proxy object"));
    };
    if data.revoked || !data.target.is_object() || !data.handler.is_object() {
        return Err(type_error("Cannot perform operation on a revoked proxy"));
    }
    Ok(data)
}

fn rooted_proxy(vm: &mut Vm, id: ObjectId) -> R<ProxyData> {
    vm.root_temp(Value::from_object(id));
    active_proxy(vm, id)
}

/// Reads the handler's trap `atom` and roots it. `None` means the handler has no trap.
#[optimize(size)]
fn trap_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handler: Value,
    atom: Atom,
) -> R<Option<Value>> {
    let trap = object_get(vm, host, handler, atom, handler)?;
    if trap.is_nullish() {
        return Ok(None);
    }
    if !is_callable_value(vm, trap) {
        let name = vm.atoms.resolve(atom).unwrap_or("");
        return Err(error_wrap(
            ErrorKind::TypeError,
            "proxy handler trap ",
            name,
            " is not a function",
        ));
    }
    vm.root_temp(trap);
    Ok(Some(trap))
}

/// Runs the handler's trap `atom` with `args`. `None` means the handler has no trap.
fn run_trap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    data: ProxyData,
    atom: Atom,
    args: &[Value],
) -> R<Option<Value>> {
    let Some(trap) = trap_for(vm, host, data.handler, atom)? else {
        return Ok(None);
    };
    call_trap(vm, host, trap, data.handler, args).map(Some)
}

/// Runs the handler's trap `trap_atom` with the target, the property key and up to two more
/// values. `None` means the handler has no trap.
fn key_trap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    data: ProxyData,
    trap_atom: Atom,
    atom: Atom,
    tail: &[Value],
) -> R<Option<Value>> {
    let Some(trap) = trap_for(vm, host, data.handler, trap_atom)? else {
        return Ok(None);
    };
    let key = atom_key(vm, atom);
    vm.root_temp(key);
    let mut args = [data.target, key, Value::UNDEFINED, Value::UNDEFINED];
    let len = tail.len() + 2;
    args[2..len].copy_from_slice(tail);
    call_trap(vm, host, trap, data.handler, &args[..len]).map(Some)
}

fn bool_trap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    data: ProxyData,
    atom: Atom,
    args: &[Value],
) -> R<Option<bool>> {
    let Some(result) = run_trap(vm, host, data, atom, args)? else {
        return Ok(None);
    };
    vm.root_temp(result);
    Ok(Some(to_bool(vm, result)))
}

fn key_bool_trap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    data: ProxyData,
    trap_atom: Atom,
    atom: Atom,
    tail: &[Value],
) -> R<Option<bool>> {
    let Some(result) = key_trap(vm, host, data, trap_atom, atom, tail)? else {
        return Ok(None);
    };
    vm.root_temp(result);
    Ok(Some(to_bool(vm, result)))
}

/// Implements the `Proxy` `[[Apply]]` internal method and its trap.
pub fn proxy_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    this_value: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(this_value);
        for &value in args {
            vm.root_temp(value);
        }
        let data = active_proxy(vm, id)?;
        if !is_callable_value(vm, data.target) {
            return Err(type_error("proxy target is not callable"));
        }
        let Some(trap) = trap_for(vm, host, data.handler, Atom::APPLY)? else {
            return call_function(vm, host, data.target, this_value, args);
        };
        let arguments = make_array_owned(vm, args.to_vec())?;
        vm.root_temp(arguments);
        let trap_args = [data.target, this_value, arguments];
        call_trap(vm, host, trap, data.handler, &trap_args)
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
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(new_target);
        for &value in args {
            vm.root_temp(value);
        }
        let data = active_proxy(vm, id)?;
        if !is_constructor_value(vm, data.target) {
            return Err(not_constructible(vm, Value::from_object(id)));
        }
        let Some(trap) = trap_for(vm, host, data.handler, Atom::CONSTRUCT)? else {
            return construct_function(vm, host, data.target, args, new_target);
        };
        let arguments = make_array_owned(vm, args.to_vec())?;
        vm.root_temp(arguments);
        let trap_args = [data.target, arguments, new_target];
        let result = call_trap(vm, host, trap, data.handler, &trap_args)?;
        vm.root_temp(result);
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
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(receiver);
        let data = active_proxy(vm, id)?;
        let Some(result) = key_trap(vm, host, data, Atom::GET, atom, &[receiver])? else {
            return object_get(vm, host, data.target, atom, receiver);
        };
        vm.root_temp(result);
        checks::get(vm, host, data.target, atom, result)?;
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
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(id));
        vm.root_temp(value);
        vm.root_temp(receiver);
        let data = active_proxy(vm, id)?;
        let Some(allowed) = key_bool_trap(vm, host, data, Atom::SET, atom, &[value, receiver])?
        else {
            return object_set(vm, host, data.target, atom, value, receiver);
        };
        if !allowed {
            return Ok(false);
        }
        checks::set(vm, host, data.target, atom, value)?;
        Ok(true)
    })
}

/// Implements the `Proxy` `[[HasProperty]]` internal method and its trap.
pub fn proxy_has(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId, atom: Atom) -> R<bool> {
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let Some(present) = key_bool_trap(vm, host, data, Atom::HAS, atom, &[])? else {
            return object_has(vm, host, data.target, atom);
        };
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
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let Some(deleted) = key_bool_trap(vm, host, data, Atom::DELETE_PROPERTY, atom, &[])? else {
            return object_delete(vm, host, data.target, atom);
        };
        if !deleted {
            return Ok(false);
        }
        let Some(target_desc) = object_get_own_descriptor(vm, host, data.target, atom)? else {
            return Ok(true);
        };
        let key_name = key_text(vm, atom);
        if !target_desc.configurable.unwrap_or(false) {
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'deleteProperty' on proxy: trap returned truish for property ",
                key_name.as_str(),
                " which is non-configurable in the proxy target",
            ));
        }
        if !object_is_extensible(vm, host, data.target)? {
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'deleteProperty' on proxy: trap returned truish for property ",
                key_name.as_str(),
                " but the proxy target is non-extensible",
            ));
        }
        Ok(true)
    })
}

/// Implements the `Proxy` `[[GetPrototypeOf]]` internal method and its trap.
pub fn proxy_get_prototype_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
) -> R<Option<ObjectId>> {
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let Some(result) = run_trap(vm, host, data, Atom::GET_PROTOTYPE_OF, &[data.target])? else {
            return object_get_proto(vm, host, data.target);
        };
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
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let proto_value = proto.map_or(Value::NULL, Value::from_object);
        let Some(allowed) = bool_trap(
            vm,
            host,
            data,
            Atom::SET_PROTOTYPE_OF,
            &[data.target, proto_value],
        )?
        else {
            return object_set_proto(vm, host, data.target, proto);
        };
        if !allowed {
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
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let Some(trap_result) = bool_trap(vm, host, data, Atom::IS_EXTENSIBLE, &[data.target])?
        else {
            return object_is_extensible(vm, host, data.target);
        };
        let target_extensible = object_is_extensible(vm, host, data.target)?;
        if trap_result != target_extensible {
            let ext = if target_extensible { "true" } else { "false" };
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'isExtensible' on proxy: trap result does not reflect extensibility of proxy target (which is '",
                ext,
                "')",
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
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let Some(trap_result) =
            bool_trap(vm, host, data, Atom::PREVENT_EXTENSIONS, &[data.target])?
        else {
            return object_prevent_extensions(vm, host, data.target);
        };
        if trap_result && object_is_extensible(vm, host, data.target)? {
            return Err(type_error(
                "'preventExtensions' on proxy: trap returned truish but the proxy target is extensible",
            ));
        }
        Ok(trap_result)
    })
}

/// Implements the `Proxy` `[[GetOwnProperty]]` internal method and its trap.
pub fn proxy_get_own_property_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<Option<PropDesc>> {
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let Some(result) = key_trap(vm, host, data, Atom::GET_OWN_PROPERTY_DESCRIPTOR, atom, &[])?
        else {
            return object_get_own_descriptor(vm, host, data.target, atom);
        };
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
        let extensible = object_is_extensible(vm, host, data.target)?;
        let Some(trap_desc) = trap_desc else {
            let Some(target_desc) = target_desc else {
                return Ok(None);
            };
            if !target_desc.configurable.unwrap_or(false) {
                return Err(error_wrap(
                    ErrorKind::TypeError,
                    "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property ",
                    key_name.as_str(),
                    " which is non-configurable in the proxy target",
                ));
            }
            if !extensible {
                return Err(error_wrap(
                    ErrorKind::TypeError,
                    "'getOwnPropertyDescriptor' on proxy: trap returned undefined for property ",
                    key_name.as_str(),
                    " which exists in the non-extensible proxy target",
                ));
            }
            return Ok(None);
        };
        let full = complete_descriptor(trap_desc);
        if !is_compatible_descriptor(vm, extensible, &full, target_desc.as_ref()) {
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'getOwnPropertyDescriptor' on proxy: trap returned descriptor for property ",
                key_name.as_str(),
                " that is incompatible with the existing property in the proxy target",
            ));
        }
        let target_config = target_desc
            .as_ref()
            .map(|d| d.configurable.unwrap_or(false));
        if !full.configurable.unwrap_or(false) && target_config != Some(false) {
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for property ",
                key_name.as_str(),
                " which is either non-existent or configurable in the proxy target",
            ));
        }
        let drops_writable = !desc_is_accessor(&full) && full.writable == Some(false);
        let target_writable = target_desc
            .as_ref()
            .is_some_and(|d| !desc_is_accessor(d) && d.writable == Some(true));
        if drops_writable && target_writable && full.configurable != Some(true) {
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'getOwnPropertyDescriptor' on proxy: trap reported non-configurable and non-writable for property ",
                key_name.as_str(),
                " which is non-configurable, writable in the proxy target",
            ));
        }
        Ok(Some(full))
    })
}

/// Implements the `Proxy` `[[DefineOwnProperty]]` internal method and its trap.
pub fn proxy_define_own_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let Some(trap) = trap_for(vm, host, data.handler, Atom::DEFINE_PROPERTY)? else {
            return object_define_own(vm, host, data.target, atom, desc);
        };
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        let key = atom_key(vm, atom);
        vm.root_temp(key);
        let desc_object = from_property_descriptor(vm, host, desc)?;
        vm.root_temp(desc_object);
        let trap_args = [data.target, key, desc_object];
        let result = call_trap(vm, host, trap, data.handler, &trap_args)?;
        vm.root_temp(result);
        if !to_bool(vm, result) {
            return Ok(false);
        }
        let target_desc = object_get_own_descriptor(vm, host, data.target, atom)?;
        let extensible = object_is_extensible(vm, host, data.target)?;
        let setting_config_false = desc.configurable == Some(false);
        let key_name = key_text(vm, atom);
        let Some(target_desc) = target_desc else {
            if !extensible {
                return Err(error_wrap(
                    ErrorKind::TypeError,
                    "'defineProperty' on proxy: trap returned truish for adding property ",
                    key_name.as_str(),
                    "  to the non-extensible proxy target",
                ));
            }
            if setting_config_false {
                return Err(error_wrap(
                    ErrorKind::TypeError,
                    "'defineProperty' on proxy: trap returned truish for defining non-configurable property ",
                    key_name.as_str(),
                    " which is either non-existent or configurable in the proxy target",
                ));
            }
            return Ok(true);
        };
        if !is_compatible_descriptor(vm, extensible, desc, Some(&target_desc)) {
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'defineProperty' on proxy: trap returned truish for adding property ",
                key_name.as_str(),
                "  that is incompatible with the existing property in the proxy target",
            ));
        }
        let drops_writable = !desc_is_accessor(&target_desc)
            && target_desc.writable == Some(true)
            && desc.writable == Some(false);
        let target_configurable = target_desc.configurable.unwrap_or(false);
        if setting_config_false && target_configurable {
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'defineProperty' on proxy: trap returned truish for defining non-configurable property ",
                key_name.as_str(),
                " which is either non-existent or configurable in the proxy target",
            ));
        }
        if !target_configurable && drops_writable {
            return Err(error_wrap(
                ErrorKind::TypeError,
                "'defineProperty' on proxy: trap returned truish for defining non-configurable property ",
                key_name.as_str(),
                " which cannot be non-writable, unless there exists a corresponding non-configurable, non-writable own property of the target object.",
            ));
        }
        Ok(true)
    })
}

/// Fails unless every key of `required` appears in `unchecked`, removing each one found.
#[optimize(size)]
fn require_included(vm: &Vm, required: &[Value], unchecked: &mut Vec<Value>) -> R<()> {
    for &key in required {
        let Some(position) = unchecked
            .iter()
            .position(|&other| same_value(vm, other, key))
        else {
            let quoted = quoted_value(vm, key);
            return Err(error_parts(
                ErrorKind::TypeError,
                &[
                    "'ownKeys' on proxy: trap result did not include ",
                    quoted.as_str(),
                ],
            ));
        };
        unchecked.remove(position);
    }
    Ok(())
}

/// Implements the `Proxy` `[[OwnPropertyKeys]]` internal method and its trap.
pub fn proxy_own_keys(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<Vec<Value>> {
    with_roots(vm, |vm| {
        let data = rooted_proxy(vm, id)?;
        let Some(result) = run_trap(vm, host, data, Atom::OWN_KEYS, &[data.target])? else {
            return object_own_keys(vm, host, data.target);
        };
        vm.root_temp(result);
        if !result.is_object() {
            return Err(type_error("CreateListFromArrayLike called on non-object"));
        }
        let trap_result = create_list_from_array_like(vm, host, result, true)?;
        for &key in &trap_result {
            vm.root_temp(key);
        }
        let duplicate = (0..trap_result.len()).any(|index| {
            let key = trap_result[index];
            trap_result[index + 1..]
                .iter()
                .any(|&other| same_value(vm, key, other))
        });
        if duplicate {
            return Err(type_error(
                "'ownKeys' on proxy: trap returned duplicate entries",
            ));
        }
        let extensible = object_is_extensible(vm, host, data.target)?;
        let target_keys = object_own_keys(vm, host, data.target)?;
        for &key in &target_keys {
            vm.root_temp(key);
        }
        let mut non_configurable: Vec<Value> = Vec::new();
        let mut configurable: Vec<Value> = Vec::new();
        for &key in &target_keys {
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
        let mut unchecked = trap_result.clone();
        require_included(vm, &non_configurable, &mut unchecked)?;
        if extensible {
            return Ok(trap_result);
        }
        require_included(vm, &configurable, &mut unchecked)?;
        if !unchecked.is_empty() {
            return Err(type_error(
                "'ownKeys' on proxy: trap returned extra keys but proxy target is non-extensible",
            ));
        }
        Ok(trap_result)
    })
}
