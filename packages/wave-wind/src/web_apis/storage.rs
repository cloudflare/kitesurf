// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `localStorage` and `sessionStorage` Web Storage bindings.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{
    HostObjData, alloc_host_with_proto, install_accessor, install_ctor, install_data,
    install_method, make_proto, with_state, with_state_mut,
};

use super::helpers::{
    arg, arg_string, global_object_id, illegal_constructor, str_value, this_obj, value_to_number,
};

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

pub(super) fn storage_is_session(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(ObjectId, bool), JsError> {
    let obj = this_obj(this)?;
    let session = with_state(|s| s.session_storage_obj == Some(obj));
    Ok((obj, session))
}

pub(super) fn storage_get_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = arg_string(vm, host, args, 0)?;
    let value = with_state(|s| {
        let map = if session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        map.get(&key).cloned()
    });
    Ok(match value {
        Some(v) => str_value(vm, &v),
        None => Value::NULL,
    })
}

pub(super) fn storage_set_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = arg_string(vm, host, args, 0)?;
    let value = arg_string(vm, host, args, 1)?;
    with_state_mut(|s| {
        let map = if session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.insert(key, value);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn storage_remove_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let key = arg_string(vm, host, args, 0)?;
    with_state_mut(|s| {
        let map = if session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.remove(&key);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn storage_clear(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    with_state_mut(|s| {
        let map = if session {
            &mut s.session_storage
        } else {
            &mut s.local_storage
        };
        map.clear();
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn storage_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let index = value_to_number(vm, host, arg(args, 0)).unwrap_or(-1.0);
    if index < 0.0 || !index.is_finite() {
        return Ok(Value::NULL);
    }
    let index = index as usize;
    let key = with_state(|s| {
        let map = if session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        let mut keys: Vec<String> = map.keys().cloned().collect();
        keys.sort();
        keys.get(index).cloned()
    });
    Ok(match key {
        Some(k) => str_value(vm, &k),
        None => Value::NULL,
    })
}

pub(super) fn storage_length_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, session) = storage_is_session(vm, host, this)?;
    let len = with_state(|s| {
        let map = if session {
            &s.session_storage
        } else {
            &s.local_storage
        };
        map.len() as u32
    });
    Ok(Value::from_u32(len))
}

pub(super) fn install_storage(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.storage = Some(proto));
    install_ctor(vm, host, "Storage", proto, illegal_constructor);
    install_method(vm, host, proto, "getItem", storage_get_item);
    install_method(vm, host, proto, "setItem", storage_set_item);
    install_method(vm, host, proto, "removeItem", storage_remove_item);
    install_method(vm, host, proto, "clear", storage_clear);
    install_method(vm, host, proto, "key", storage_key);
    install_accessor(vm, host, proto, "length", Some(storage_length_getter), None);

    let local_handle = with_state_mut(|s| {
        s.host_objs
            .alloc(HostObjData::Storage { is_session: false })
    });
    let local = alloc_host_with_proto(vm, local_handle, Some(proto));
    let session_handle =
        with_state_mut(|s| s.host_objs.alloc(HostObjData::Storage { is_session: true }));
    let session = alloc_host_with_proto(vm, session_handle, Some(proto));
    with_state_mut(|s| {
        s.local_storage_obj = Some(local);
        s.session_storage_obj = Some(session);
    });
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "localStorage",
        Value::from_object(local),
        true,
        true,
        true,
    );
    install_data(
        vm,
        host,
        global,
        "sessionStorage",
        Value::from_object(session),
        true,
        true,
        true,
    );
}
