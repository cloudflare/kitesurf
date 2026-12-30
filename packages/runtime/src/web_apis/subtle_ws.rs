// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host-bridged `crypto.subtle`, `CryptoKey` and `WebSocket` page bindings.

use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{
    NativeFnPtr, Vm, define_own_property, get_element, get_property, is_callable,
    own_property_keys, set_element, set_property,
};

use crate::state::{
    PendingCrypto, WsConnection, WsOutboundEvent, install_ctor, install_data, install_method,
    make_js_array, make_proto, type_error, with_state, with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};

use super::blob::new_blob_object;
use super::dom_exception::{make_dom_exception, throw_dom_exception};
use super::encoding::{base64_encode, make_uint8_array, read_bytes_value};
use super::event_dispatch::dispatch_object_event;
use super::event_init::create_event_obj;
use super::headers::js_array_to_bytes;
use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, define_hidden_str, define_prop,
    get_global_prop, get_hidden, get_hidden_string, get_prop_named, get_prop_str, global_object_id,
    illegal_constructor, install_symbol_data, json_parse, new_object_with_proto, set_hidden,
    set_prop_named, str_value, this_obj, to_bool, value_to_number, value_to_string,
};

const CRYPTO_NEW_PROMISE_GLOBAL: &str = "__ks_crypto_new_promise";
const CRYPTO_SETTLE_GLOBAL: &str = "__ks_crypto_settle";
const DELIVER_CRYPTO_GLOBAL: &str = "__ks_deliver_crypto_result";
const DELIVER_WS_GLOBAL: &str = "__ks_deliver_ws_event";

const CRYPTO_KEY_HANDLE: &str = "__ks_crypto_key_handle";
const CRYPTO_KEY_TYPE: &str = "__ks_crypto_key_type";
const CRYPTO_KEY_EXTRACTABLE: &str = "__ks_crypto_key_extractable";
const CRYPTO_KEY_ALGORITHM: &str = "__ks_crypto_key_algorithm";
const CRYPTO_KEY_USAGES: &str = "__ks_crypto_key_usages";

const WS_ID: &str = "__ks_ws_id";
const WS_URL: &str = "__ks_ws_url";
const WS_PROTOCOL: &str = "__ks_ws_protocol";
const WS_READY_STATE: &str = "__ks_ws_ready_state";
const WS_BINARY_TYPE: &str = "__ks_ws_binary_type";

const CRYPTO_HELPERS_JS: &str = r#"(function(g, ks){
  var PromiseCtor = g.Promise, objectCreate = g.Object.create;
  var pending = objectCreate(null);
  ks.cryptoNewPromise = function(id) {
    var resolve, reject;
    var promise = new PromiseCtor(function(res, rej) { resolve = res; reject = rej; });
    pending["$" + id] = { promise: promise, resolve: resolve, reject: reject };
    return promise;
  };
  ks.cryptoSettle = function(id, ok, value) {
    var key = "$" + id, entry = pending[key];
    if (!entry) return false;
    delete pending[key];
    if (ok) entry.resolve(value); else entry.reject(value);
    return true;
  };
})"#;

/// Installs `crypto.subtle`, `CryptoKey` and the bridged `WebSocket` API.
pub(super) fn install_subtle_ws(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: Value) {
    let global_id = global.as_object().unwrap_or_else(|| global_object_id(vm));
    install_subtle_crypto(vm, host, Value::from_object(global_id));
    install_crypto_key(vm, host);
    install_crypto_helpers(vm, host);
    install_web_socket(vm, host);
    install_delivery_hooks(vm, host, global_id);
}

fn define_function_meta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    func: Value,
    name: &str,
    length: u32,
) {
    let Some(id) = func.as_object() else {
        return;
    };
    let name_value = str_value(vm, name);
    install_data(vm, host, id, "name", name_value, false, false, true);
    install_data(
        vm,
        host,
        id,
        "length",
        Value::from_i32(length as i32),
        false,
        false,
        true,
    );
}

fn install_named_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    length: u32,
    func: NativeFnPtr,
) {
    let atom = vm.intern(name);
    let value = vm.register_native(atom, func);
    define_function_meta(vm, host, value, name, length);
    install_data(vm, host, target, name, value, true, false, true);
}

fn install_named_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    getter: Option<NativeFnPtr>,
    setter: Option<NativeFnPtr>,
) {
    let atom = vm.intern(name);
    let get = getter.map(|func| {
        let value = vm.register_native(atom, func);
        define_function_meta(vm, host, value, &format!("get {name}"), 0);
        value
    });
    let set = setter.map(|func| {
        let value = vm.register_native(atom, func);
        define_function_meta(vm, host, value, &format!("set {name}"), 0);
        value
    });
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get,
        set,
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = define_own_property(vm, host, Value::from_object(target), key, &desc);
}

fn install_subtle_crypto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: Value) {
    let proto = make_proto(vm, None);
    let ctor = install_ctor(vm, host, "SubtleCrypto", proto, illegal_constructor);
    define_function_meta(vm, host, Value::from_object(ctor), "SubtleCrypto", 0);
    let subtle_tag = str_value(vm, "SubtleCrypto");
    install_symbol_data(vm, host, proto, "toStringTag", subtle_tag);
    install_named_method(vm, host, proto, "digest", 2, subtle_digest);
    install_named_method(vm, host, proto, "generateKey", 3, subtle_generate_key);
    install_named_method(vm, host, proto, "importKey", 5, subtle_import_key);
    install_named_method(vm, host, proto, "exportKey", 2, subtle_export_key);
    install_named_method(vm, host, proto, "sign", 3, subtle_sign);
    install_named_method(vm, host, proto, "verify", 4, subtle_verify);
    install_named_method(vm, host, proto, "encrypt", 3, subtle_encrypt);
    install_named_method(vm, host, proto, "decrypt", 3, subtle_decrypt);
    install_named_method(vm, host, proto, "deriveBits", 3, subtle_derive_bits);
    install_named_method(vm, host, proto, "deriveKey", 5, subtle_derive_key);
    install_named_method(vm, host, proto, "wrapKey", 4, subtle_wrap_key);
    install_named_method(vm, host, proto, "unwrapKey", 7, subtle_unwrap_key);
    if let Ok(crypto) = get_prop_named(vm, host, global, "crypto")
        && crypto.is_object()
        && let Ok(subtle) = get_prop_named(vm, host, crypto, "subtle")
        && let Some(subtle_id) = subtle.as_object()
    {
        set_object_proto(vm, subtle_id, Some(proto));
    }
}

fn set_object_proto(vm: &mut Vm, obj: ObjectId, proto: Option<ObjectId>) {
    let mut header = vm.heap.header(obj);
    header.proto = proto;
    vm.heap.set_header(obj, &header);
}

macro_rules! subtle_op {
    ($name:ident, $op:literal) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            subtle_queue(vm, host, $op, args)
        }
    };
}

subtle_op!(subtle_digest, "digest");
subtle_op!(subtle_generate_key, "generateKey");
subtle_op!(subtle_import_key, "importKey");
subtle_op!(subtle_export_key, "exportKey");
subtle_op!(subtle_sign, "sign");
subtle_op!(subtle_verify, "verify");
subtle_op!(subtle_encrypt, "encrypt");
subtle_op!(subtle_decrypt, "decrypt");
subtle_op!(subtle_derive_bits, "deriveBits");
subtle_op!(subtle_derive_key, "deriveKey");
subtle_op!(subtle_wrap_key, "wrapKey");
subtle_op!(subtle_unwrap_key, "unwrapKey");

fn subtle_queue(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: &str,
    args: &[Value],
) -> Result<Value, JsError> {
    let args_json = serialize_subtle_args(vm, host, op, args)?;
    let id = with_state_mut(|s| {
        s.next_crypto_id = s.next_crypto_id.wrapping_add(1).max(1);
        let id = s.next_crypto_id;
        s.pending_crypto.push(PendingCrypto {
            id,
            op: op.to_owned(),
            args_json,
            emitted: false,
        });
        id
    });
    let helper = crate::state::hooks_get(vm, host, "cryptoNewPromise");
    if !is_callable(vm, helper) {
        return Err(type_error("crypto.subtle is unavailable"));
    }
    vm.call_value(helper, Value::UNDEFINED, &[Value::from_u32(id)], host)
}

fn usages_arg_index(op: &str) -> Option<usize> {
    match op {
        "generateKey" => Some(2),
        "importKey" | "deriveKey" => Some(4),
        "unwrapKey" => Some(6),
        _ => None,
    }
}

fn serialize_subtle_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: &str,
    args: &[Value],
) -> Result<String, JsError> {
    let usages_index = usages_arg_index(op);
    let mut out = String::from("[");
    for (index, &value) in args.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let value = if Some(index) == usages_index {
            coerce_sequence_arg(vm, host, value)?
        } else {
            value
        };
        write_arg_json(vm, host, value, &mut out, 0)?;
    }
    out.push(']');
    Ok(out)
}

fn coerce_sequence_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    if value.is_undefined() || value.is_null() {
        return Ok(value);
    }
    let Some(obj_id) = value.as_object() else {
        return Ok(value);
    };
    if vm.heap.kind_of(obj_id) == ObjectKind::Array {
        return Ok(value);
    }
    let array_ctor = get_global_prop(vm, host, "Array")?;
    if !array_ctor.is_object() {
        return Ok(value);
    }
    let from = get_prop_named(vm, host, array_ctor, "from")?;
    if !is_callable(vm, from) {
        return Ok(value);
    }
    vm.call_value(from, array_ctor, &[value], host)
}

fn write_arg_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    out: &mut String,
    depth: usize,
) -> Result<(), JsError> {
    if depth > 32 {
        out.push_str("null");
        return Ok(());
    }
    if value.is_undefined() {
        out.push_str("{\"$undefined\":true}");
        return Ok(());
    }
    if value.is_null() {
        out.push_str("null");
        return Ok(());
    }
    if let Some(flag) = value.as_bool() {
        out.push_str(if flag { "true" } else { "false" });
        return Ok(());
    }
    if let Some(number) = num_from_value(value) {
        write_json_number(out, number);
        return Ok(());
    }
    if value.is_string() {
        with_js_str(vm, value, |text| push_json_quoted(out, text));
        return Ok(());
    }
    let Some(obj_id) = value.as_object() else {
        out.push_str("null");
        return Ok(());
    };
    let kind = vm.heap.kind_of(obj_id);
    if matches!(kind, ObjectKind::ArrayBuffer | ObjectKind::TypedArray) {
        let bytes = read_bytes_value(vm, host, value)?;
        out.push_str("{\"$bytes\":\"");
        out.push_str(&base64_encode(&bytes));
        out.push_str("\"}");
        return Ok(());
    }
    if kind == ObjectKind::Array {
        write_array_json(vm, host, value, out, depth)?;
        return Ok(());
    }
    if let Some(handle) = crypto_key_handle(vm, host, obj_id)? {
        out.push_str("{\"$key\":");
        out.push_str(&handle.to_string());
        out.push('}');
        return Ok(());
    }
    write_object_json(vm, host, value, out, depth)?;
    Ok(())
}

fn write_array_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    out: &mut String,
    depth: usize,
) -> Result<(), JsError> {
    let len = array_len(vm, host, value);
    out.push('[');
    for index in 0..len {
        if index > 0 {
            out.push(',');
        }
        let item = get_element(vm, host, value, Value::from_i32(index as i32))?;
        write_arg_json(vm, host, item, out, depth + 1)?;
    }
    out.push(']');
    Ok(())
}

fn write_object_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    out: &mut String,
    depth: usize,
) -> Result<(), JsError> {
    let keys = own_property_keys(vm, host, value)?;
    out.push('{');
    let mut first = true;
    for key in keys {
        let Some(sid) = key.as_string() else {
            continue;
        };
        let name = vm.heap.string_lossy(sid).unwrap_or_default();
        if name.starts_with("__ks") {
            continue;
        }
        let atom = vm.intern(&name);
        let item = get_property(vm, host, value, atom)?;
        if item.is_undefined() {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        push_json_quoted(out, &name);
        out.push(':');
        write_arg_json(vm, host, item, out, depth + 1)?;
    }
    out.push('}');
    Ok(())
}

fn push_json_quoted(out: &mut String, input: &str) {
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_json_number(out: &mut String, value: f64) {
    if !value.is_finite() {
        out.push_str("null");
    } else if value == 0.0 {
        out.push('0');
    } else if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0 {
        out.push_str(&(value as i64).to_string());
    } else {
        out.push_str(&value.to_string());
    }
}

fn num_from_value(value: Value) -> Option<f64> {
    value.as_f64()
}

fn crypto_key_handle(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Option<u32>, JsError> {
    let value = get_hidden(vm, host, obj, CRYPTO_KEY_HANDLE)?;
    Ok(num_from_value(value)
        .map(|number| number as u32)
        .filter(|handle| *handle > 0))
}

fn install_crypto_key(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    let ctor = install_ctor(vm, host, "CryptoKey", proto, illegal_constructor);
    define_function_meta(vm, host, Value::from_object(ctor), "CryptoKey", 1);
    let key_tag = str_value(vm, "CryptoKey");
    install_symbol_data(vm, host, proto, "toStringTag", key_tag);
    install_named_accessor(vm, host, proto, "type", Some(crypto_key_type_get), None);
    install_named_accessor(
        vm,
        host,
        proto,
        "extractable",
        Some(crypto_key_extractable_get),
        None,
    );
    install_named_accessor(
        vm,
        host,
        proto,
        "algorithm",
        Some(crypto_key_algorithm_get),
        None,
    );
    install_named_accessor(vm, host, proto, "usages", Some(crypto_key_usages_get), None);
}

fn require_crypto_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<ObjectId, JsError> {
    let obj = this_obj(this)?;
    if crypto_key_handle(vm, host, obj)?.is_none() {
        return Err(type_error("Illegal invocation"));
    }
    Ok(obj)
}

fn crypto_key_type_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = require_crypto_key(vm, host, this)?;
    get_hidden(vm, host, obj, CRYPTO_KEY_TYPE)
}

fn crypto_key_extractable_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = require_crypto_key(vm, host, this)?;
    get_hidden(vm, host, obj, CRYPTO_KEY_EXTRACTABLE)
}

fn crypto_key_algorithm_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = require_crypto_key(vm, host, this)?;
    get_hidden(vm, host, obj, CRYPTO_KEY_ALGORITHM)
}

fn crypto_key_usages_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = require_crypto_key(vm, host, this)?;
    get_hidden(vm, host, obj, CRYPTO_KEY_USAGES)
}

fn make_crypto_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    handle: u32,
    key_type: &str,
    extractable: bool,
    usages: Value,
    algorithm: Value,
) -> Result<Value, JsError> {
    let proto = ctor_proto(vm, host, "CryptoKey")?;
    let obj = new_object_with_proto(vm, proto);
    define_hidden(vm, host, obj, CRYPTO_KEY_HANDLE, Value::from_u32(handle));
    let key_type_val = str_value(vm, key_type);
    define_hidden(vm, host, obj, CRYPTO_KEY_TYPE, key_type_val);
    define_hidden(vm, host, obj, CRYPTO_KEY_EXTRACTABLE, bool_val(extractable));
    define_hidden(vm, host, obj, CRYPTO_KEY_ALGORITHM, algorithm);
    let usages_value = if usages.is_object() {
        usages
    } else {
        make_js_array(vm, host, &[], None)
    };
    define_hidden(vm, host, obj, CRYPTO_KEY_USAGES, usages_value);
    Ok(Value::from_object(obj))
}

fn ctor_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
) -> Result<Option<ObjectId>, JsError> {
    let ctor = get_global_prop(vm, host, name)?;
    if !ctor.is_object() {
        return Ok(None);
    }
    let proto = get_prop_named(vm, host, ctor, "prototype")?;
    Ok(proto.as_object())
}

fn install_crypto_helpers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let hooks = crate::state::hooks_object(vm);
    let global = vm
        .global_object
        .map(Value::from_object)
        .unwrap_or(Value::UNDEFINED);
    if let Ok(func) = vm.eval_source(CRYPTO_HELPERS_JS, host) {
        let _ = vm.call_value(func, Value::UNDEFINED, &[global, hooks], host);
    }
}

fn install_delivery_hooks(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _global: ObjectId) {
    let crypto_atom = vm.intern("deliverCrypto");
    let crypto = vm.register_native(crypto_atom, crypto_deliver_hook);
    crate::state::hooks_set(vm, host, "deliverCrypto", crypto);
    let ws_atom = vm.intern("deliverWs");
    let ws = vm.register_native(ws_atom, ws_deliver_hook);
    crate::state::hooks_set(vm, host, "deliverWs", ws);
}

fn payload_text(vm: &Vm, value: Value) -> String {
    if value.is_string() {
        return with_js_str(vm, value, |text| text.to_owned());
    }
    String::new()
}

fn crypto_deliver_hook(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = payload_text(vm, arg(args, 0));
    if text.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let payload = json_parse(vm, host, &text)?;
    let id = get_prop_named(vm, host, payload, "id")
        .ok()
        .and_then(num_from_value)
        .unwrap_or(0.0) as u32;
    if id == 0 {
        return Ok(Value::UNDEFINED);
    }
    let ok = get_prop_named(vm, host, payload, "ok")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    with_state_mut(|s| s.pending_crypto.retain(|pending| pending.id != id));
    let settlement = if ok {
        let result = get_prop_named(vm, host, payload, "result")?;
        decode_crypto_result(vm, host, result)?
    } else {
        decode_crypto_error(vm, host, payload)?
    };
    let helper = crate::state::hooks_get(vm, host, "cryptoSettle");
    if is_callable(vm, helper) {
        let _ = vm.call_value(
            helper,
            Value::UNDEFINED,
            &[Value::from_u32(id), bool_val(ok), settlement],
            host,
        )?;
    }
    Ok(Value::UNDEFINED)
}

fn decode_crypto_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    payload: Value,
) -> Result<Value, JsError> {
    let error = get_prop_named(vm, host, payload, "error").unwrap_or(Value::UNDEFINED);
    let (name, message) = if error.is_object() {
        let name = get_prop_str(vm, host, error, "name");
        let message = get_prop_str(vm, host, error, "message");
        let name = if name.is_empty() {
            "OperationError".to_owned()
        } else {
            name
        };
        let message = if message.is_empty() {
            "The operation failed.".to_owned()
        } else {
            message
        };
        (name, message)
    } else if error.is_string() {
        (
            "OperationError".to_owned(),
            with_js_str(vm, error, |text| text.to_owned()),
        )
    } else {
        (
            "OperationError".to_owned(),
            "The operation failed.".to_owned(),
        )
    };
    if name == "TypeError"
        && let Ok(ctor) = get_global_prop(vm, host, "TypeError")
        && ctor.is_object()
    {
        let message_value = str_value(vm, &message);
        return vm.construct_value_with_target(host, ctor, &[message_value], ctor);
    }
    make_dom_exception(vm, host, &name, &message)
}

fn decode_crypto_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
) -> Result<Value, JsError> {
    let kind = get_prop_str(vm, host, result, "kind");
    match kind.as_str() {
        "bool" | "string" | "json" => get_prop_named(vm, host, result, "value"),
        "bytes" => {
            let text = get_prop_str(vm, host, result, "base64");
            let bytes = crate::state::base64_decode(&text);
            let view = make_uint8_array(vm, host, &bytes)?;
            get_prop_named(vm, host, view, "buffer")
        }
        "key" => {
            let record = get_prop_named(vm, host, result, "key")?;
            decode_crypto_key_record(vm, host, record)
        }
        "keyPair" => {
            let public = get_prop_named(vm, host, result, "publicKey")?;
            let private = get_prop_named(vm, host, result, "privateKey")?;
            let public_value = decode_crypto_key_record(vm, host, public)?;
            let private_value = decode_crypto_key_record(vm, host, private)?;
            let pair = new_object_with_proto(vm, None);
            install_data(vm, host, pair, "publicKey", public_value, true, true, true);
            install_data(
                vm,
                host,
                pair,
                "privateKey",
                private_value,
                true,
                true,
                true,
            );
            Ok(Value::from_object(pair))
        }
        _ => Ok(Value::UNDEFINED),
    }
}

fn decode_crypto_key_record(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: Value,
) -> Result<Value, JsError> {
    let handle = get_prop_named(vm, host, record, "handle")
        .ok()
        .and_then(num_from_value)
        .unwrap_or(0.0) as u32;
    let key_type = get_prop_str(vm, host, record, "type");
    let key_type = if key_type.is_empty() {
        "secret".to_owned()
    } else {
        key_type
    };
    let extractable = get_prop_named(vm, host, record, "extractable")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    let usages = get_prop_named(vm, host, record, "usages").unwrap_or(Value::UNDEFINED);
    let algorithm = get_prop_named(vm, host, record, "algorithm").unwrap_or(Value::UNDEFINED);
    let algorithm = revive_crypto_markers(vm, host, algorithm)?;
    make_crypto_key(vm, host, handle, &key_type, extractable, usages, algorithm)
}

fn revive_crypto_markers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    let Some(obj_id) = value.as_object() else {
        return Ok(value);
    };
    if let Ok(bytes_text) = get_prop_named(vm, host, value, "$bytes")
        && let Some(sid) = bytes_text.as_string()
    {
        let text = vm.heap.string_lossy(sid).unwrap_or_default();
        let bytes = crate::state::base64_decode(&text);
        return make_uint8_array(vm, host, &bytes);
    }
    if let Ok(flag) = get_prop_named(vm, host, value, "$undefined")
        && to_bool(vm, flag)
    {
        return Ok(Value::UNDEFINED);
    }
    if vm.heap.kind_of(obj_id) == ObjectKind::Array {
        let len = array_len(vm, host, value);
        for index in 0..len {
            let item = get_element(vm, host, value, Value::from_i32(index as i32))?;
            let revived = revive_crypto_markers(vm, host, item)?;
            set_element(
                vm,
                host,
                value,
                Value::from_i32(index as i32),
                revived,
                false,
            )?;
        }
        return Ok(value);
    }
    let keys = own_property_keys(vm, host, value)?;
    for key in keys {
        let Some(sid) = key.as_string() else {
            continue;
        };
        let name = vm.heap.string_lossy(sid).unwrap_or_default();
        if name.starts_with('$') {
            continue;
        }
        let atom = vm.intern(&name);
        let item = get_property(vm, host, value, atom)?;
        let revived = revive_crypto_markers(vm, host, item)?;
        if revived != item {
            set_property(vm, host, value, atom, revived, false)?;
        }
    }
    Ok(value)
}

fn install_web_socket(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    let ctor = install_ctor(vm, host, "WebSocket", proto, websocket_ctor);
    define_function_meta(vm, host, Value::from_object(ctor), "WebSocket", 1);
    let ws_tag = str_value(vm, "WebSocket");
    install_symbol_data(vm, host, proto, "toStringTag", ws_tag);
    install_named_method(vm, host, proto, "send", 1, websocket_send);
    install_named_method(vm, host, proto, "close", 0, websocket_close);
    install_named_accessor(vm, host, proto, "url", Some(websocket_url_get), None);
    install_named_accessor(
        vm,
        host,
        proto,
        "protocol",
        Some(websocket_protocol_get),
        None,
    );
    install_named_accessor(
        vm,
        host,
        proto,
        "extensions",
        Some(websocket_extensions_get),
        None,
    );
    install_named_accessor(
        vm,
        host,
        proto,
        "readyState",
        Some(websocket_ready_state_get),
        None,
    );
    install_named_accessor(
        vm,
        host,
        proto,
        "bufferedAmount",
        Some(websocket_buffered_amount_get),
        None,
    );
    install_named_accessor(
        vm,
        host,
        proto,
        "binaryType",
        Some(websocket_binary_type_get),
        Some(websocket_binary_type_set),
    );
    for (name, value) in [
        ("CONNECTING", 0),
        ("OPEN", 1),
        ("CLOSING", 2),
        ("CLOSED", 3),
    ] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }
}

fn websocket_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "TypeError",
            "Failed to construct 'WebSocket': 1 argument required, but only 0 present.",
        ));
    }
    let raw = value_to_string(vm, host, arg(args, 0))?;
    let protocols = parse_ws_protocols(vm, host, arg(args, 1))?;
    let Some(mut resolved) = with_state(|s| s.resolve_url(&raw)) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to construct 'WebSocket': The URL is invalid.",
        ));
    };
    let scheme = resolved.scheme().to_owned();
    match scheme.as_str() {
        "http" => {
            let _ = resolved.set_scheme("ws");
        }
        "https" => {
            let _ = resolved.set_scheme("wss");
        }
        "ws" | "wss" => {}
        other => {
            let message = format!(
                "Failed to construct 'WebSocket': The URL's scheme must be either 'http', \
                 'https', 'ws', or 'wss'. '{other}' is not allowed."
            );
            return Err(throw_dom_exception(vm, host, "SyntaxError", &message));
        }
    }
    resolved.set_fragment(None);
    let url_text = resolved.to_string();
    let proto = ctor_proto(vm, host, "WebSocket")?;
    let obj = new_object_with_proto(vm, proto);
    let id = with_state_mut(|s| {
        s.next_ws_id = s.next_ws_id.wrapping_add(1).max(1);
        s.next_ws_id
    });
    define_hidden(vm, host, obj, WS_ID, Value::from_u32(id));
    define_hidden_str(vm, host, obj, WS_URL, &url_text);
    define_hidden_str(vm, host, obj, WS_PROTOCOL, "");
    define_hidden(vm, host, obj, WS_READY_STATE, Value::from_i32(0));
    define_hidden_str(vm, host, obj, WS_BINARY_TYPE, "blob");
    for name in ["onopen", "onmessage", "onerror", "onclose"] {
        define_prop(vm, host, obj, name, Value::NULL);
    }
    with_state_mut(|s| {
        s.ws_connections.insert(
            id,
            WsConnection {
                obj: Value::from_object(obj),
                buffered: 0,
            },
        );
        s.ws_events.push(WsOutboundEvent::Open {
            id,
            url: url_text,
            protocols,
        });
    });
    Ok(Value::from_object(obj))
}

fn parse_ws_protocols(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<String>, JsError> {
    if value.is_undefined() || value.is_null() {
        return Ok(Vec::new());
    }
    if !value.is_object() {
        return Ok(vec![value_to_string(vm, host, value)?]);
    }
    let len = array_len(vm, host, value);
    let mut protocols = Vec::with_capacity(len);
    for index in 0..len {
        let item = get_element(vm, host, value, Value::from_i32(index as i32))?;
        protocols.push(value_to_string(vm, host, item)?);
    }
    Ok(protocols)
}

fn require_ws(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(ObjectId, u32), JsError> {
    let obj = this_obj(this)?;
    let id = ws_id_of(vm, host, obj)?;
    Ok((obj, id))
}

fn ws_id_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> Result<u32, JsError> {
    let value = get_hidden(vm, host, obj, WS_ID)?;
    num_from_value(value)
        .map(|number| number as u32)
        .filter(|id| *id > 0)
        .ok_or_else(|| type_error("Illegal invocation"))
}

fn ws_ready_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> i32 {
    get_hidden(vm, host, obj, WS_READY_STATE)
        .ok()
        .and_then(num_from_value)
        .unwrap_or(0.0) as i32
}

fn websocket_url_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_ws(vm, host, this)?;
    get_hidden(vm, host, obj, WS_URL)
}

fn websocket_protocol_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_ws(vm, host, this)?;
    get_hidden(vm, host, obj, WS_PROTOCOL)
}

fn websocket_extensions_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    require_ws(vm, host, this)?;
    Ok(str_value(vm, ""))
}

fn websocket_ready_state_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_ws(vm, host, this)?;
    get_hidden(vm, host, obj, WS_READY_STATE)
}

fn websocket_buffered_amount_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, id) = require_ws(vm, host, this)?;
    let amount = with_state(|s| {
        s.ws_connections
            .get(&id)
            .map_or(0usize, |conn| conn.buffered)
    });
    Ok(Value::from_u32(amount.min(u32::MAX as usize) as u32))
}

fn websocket_binary_type_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_ws(vm, host, this)?;
    get_hidden(vm, host, obj, WS_BINARY_TYPE)
}

fn websocket_binary_type_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (obj, _) = require_ws(vm, host, this)?;
    let value = arg_string(vm, host, args, 0)?;
    if value == "blob" || value == "arraybuffer" {
        let bt = str_value(vm, &value);
        set_hidden(vm, host, obj, WS_BINARY_TYPE, bt)?;
    }
    Ok(Value::UNDEFINED)
}

fn websocket_send(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (obj, id) = require_ws(vm, host, this)?;
    if args.is_empty() {
        return Err(type_error(
            "Failed to execute 'send' on 'WebSocket': 1 argument required, but only 0 present.",
        ));
    }
    let ready = ws_ready_state(vm, host, obj);
    if ready == 0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.",
        ));
    }
    if ready != 1 {
        return Ok(Value::UNDEFINED);
    }
    let (event, length) = websocket_send_event(vm, host, id, arg(args, 0))?;
    with_state_mut(|s| {
        if let Some(conn) = s.ws_connections.get_mut(&id) {
            conn.buffered = conn.buffered.saturating_add(length);
        }
        s.ws_events.push(event);
    });
    Ok(Value::UNDEFINED)
}

fn websocket_send_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: u32,
    data: Value,
) -> Result<(WsOutboundEvent, usize), JsError> {
    if data.is_string() {
        let text = with_js_str(vm, data, |text| text.to_owned());
        let length = text.len();
        return Ok((
            WsOutboundEvent::Send {
                id,
                text: Some(text),
                data: None,
            },
            length,
        ));
    }
    if let Some(obj_id) = data.as_object() {
        if let Ok(blob_bytes) = get_hidden(vm, host, obj_id, "__ks_blob_bytes")
            && blob_bytes.is_object()
        {
            let bytes = js_array_to_bytes(vm, host, blob_bytes)?;
            let length = bytes.len();
            return Ok((
                WsOutboundEvent::Send {
                    id,
                    text: None,
                    data: Some(bytes),
                },
                length,
            ));
        }
        let kind = vm.heap.kind_of(obj_id);
        if matches!(kind, ObjectKind::ArrayBuffer | ObjectKind::TypedArray) {
            let bytes = read_bytes_value(vm, host, data)?;
            let length = bytes.len();
            return Ok((
                WsOutboundEvent::Send {
                    id,
                    text: None,
                    data: Some(bytes),
                },
                length,
            ));
        }
    }
    let text = value_to_string(vm, host, data)?;
    let length = text.len();
    Ok((
        WsOutboundEvent::Send {
            id,
            text: Some(text),
            data: None,
        },
        length,
    ))
}

fn websocket_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (obj, id) = require_ws(vm, host, this)?;
    let ready = ws_ready_state(vm, host, obj);
    if ready == 2 || ready == 3 {
        return Ok(Value::UNDEFINED);
    }
    let code_value = arg(args, 0);
    let mut code = 1000u16;
    if !code_value.is_undefined() {
        let number = value_to_number(vm, host, code_value)?;
        let value = number as i64;
        let valid = number.is_finite()
            && number.fract() == 0.0
            && (value == 1000 || (3000..=4999).contains(&value));
        if !valid {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidAccessError",
                "Failed to execute 'close' on 'WebSocket': The code must be either 1000, \
                 or between 3000 and 4999.",
            ));
        }
        code = value as u16;
    }
    let reason = if args.len() > 1 && !arg(args, 1).is_undefined() {
        value_to_string(vm, host, arg(args, 1))?
    } else {
        String::new()
    };
    if reason.len() > 123 {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to execute 'close' on 'WebSocket': The close reason must not be greater \
             than 123 UTF-8 bytes.",
        ));
    }
    set_hidden(vm, host, obj, WS_READY_STATE, Value::from_i32(2))?;
    with_state_mut(|s| {
        s.ws_events
            .push(WsOutboundEvent::Close { id, code, reason });
    });
    Ok(Value::UNDEFINED)
}

fn ws_deliver_hook(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = payload_text(vm, arg(args, 0));
    if text.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let payload = json_parse(vm, host, &text)?;
    let id = get_prop_named(vm, host, payload, "id")
        .ok()
        .and_then(num_from_value)
        .unwrap_or(0.0) as u32;
    if id == 0 {
        return Ok(Value::UNDEFINED);
    }
    let Some(obj_val) = with_state(|s| s.ws_connections.get(&id).map(|conn| conn.obj)) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(obj) = obj_val.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let kind = get_prop_str(vm, host, payload, "kind");
    match kind.as_str() {
        "open" => ws_deliver_open(vm, host, obj, payload)?,
        "message" => ws_deliver_message(vm, host, obj, payload)?,
        "error" => ws_deliver_error(vm, host, obj)?,
        "close" => ws_deliver_close(vm, host, obj, id, payload)?,
        _ => {}
    }
    Ok(Value::UNDEFINED)
}

fn ws_deliver_open(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    payload: Value,
) -> Result<(), JsError> {
    let protocol = get_prop_str(vm, host, payload, "protocol");
    let protocol_value = str_value(vm, &protocol);
    set_hidden(vm, host, obj, WS_PROTOCOL, protocol_value)?;
    if ws_ready_state(vm, host, obj) != 0 {
        return Ok(());
    }
    set_hidden(vm, host, obj, WS_READY_STATE, Value::from_i32(1))?;
    let event = create_event_obj(vm, host, "Event", "open", false, false);
    let _ = dispatch_object_event(vm, host, obj, event);
    Ok(())
}

fn ws_deliver_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    payload: Value,
) -> Result<(), JsError> {
    let data = ws_message_data(vm, host, obj, payload)?;
    let origin = ws_origin_value(vm, host, obj);
    let event = create_event_obj(vm, host, "MessageEvent", "message", false, false);
    if event.as_object().is_some() {
        let _ = set_prop_named(vm, host, event, "data", data);
        let _ = set_prop_named(vm, host, event, "origin", origin);
    }
    let _ = dispatch_object_event(vm, host, obj, event);
    Ok(())
}

fn ws_message_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    payload: Value,
) -> Result<Value, JsError> {
    if let Ok(text) = get_prop_named(vm, host, payload, "text")
        && text.is_string()
    {
        return Ok(text);
    }
    let encoded = get_prop_str(vm, host, payload, "dataBase64");
    let bytes = crate::state::base64_decode(&encoded);
    let binary_type = get_hidden_string(vm, host, obj, WS_BINARY_TYPE)?.unwrap_or_default();
    if binary_type == "arraybuffer" {
        let view = make_uint8_array(vm, host, &bytes)?;
        get_prop_named(vm, host, view, "buffer")
    } else {
        let blob = new_blob_object(vm, host, &bytes, "")?;
        Ok(Value::from_object(blob))
    }
}

fn ws_origin_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> Value {
    let url = get_hidden_string(vm, host, obj, WS_URL)
        .ok()
        .flatten()
        .unwrap_or_default();
    let origin = ws_origin_of(&url);
    str_value(vm, &origin)
}

fn ws_origin_of(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return String::new();
    };
    let scheme = parsed.scheme().to_owned();
    match scheme.as_str() {
        "ws" => {
            let _ = parsed.set_scheme("http");
        }
        "wss" => {
            let _ = parsed.set_scheme("https");
        }
        _ => {}
    }
    parsed.origin().ascii_serialization()
}

fn ws_deliver_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(), JsError> {
    let event = create_event_obj(vm, host, "Event", "error", false, false);
    let _ = dispatch_object_event(vm, host, obj, event);
    Ok(())
}

fn ws_deliver_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    id: u32,
    payload: Value,
) -> Result<(), JsError> {
    set_hidden(vm, host, obj, WS_READY_STATE, Value::from_i32(3))?;
    let code = get_prop_named(vm, host, payload, "code")
        .ok()
        .and_then(num_from_value)
        .unwrap_or(1005.0) as u32;
    let reason = get_prop_str(vm, host, payload, "reason");
    let was_clean = get_prop_named(vm, host, payload, "wasClean")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    let event = create_event_obj(vm, host, "CloseEvent", "close", false, false);
    if event.as_object().is_some() {
        let _ = set_prop_named(vm, host, event, "code", Value::from_u32(code));
        let reason_value = str_value(vm, &reason);
        let _ = set_prop_named(vm, host, event, "reason", reason_value);
        let _ = set_prop_named(vm, host, event, "wasClean", bool_val(was_clean));
    }
    let _ = dispatch_object_event(vm, host, obj, event);
    with_state_mut(|s| {
        s.ws_connections.remove(&id);
    });
    Ok(())
}
