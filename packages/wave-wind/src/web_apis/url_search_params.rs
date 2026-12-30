// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `URLSearchParams` implementation and prototype installer.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, is_callable, own_enumerable_keys};

use crate::binding_macros::IntoJs;
use crate::idl::BindingContext;
use crate::idl::types::UrlSearchParamsIdl;
use crate::state::{make_js_array, make_proto, type_error, with_state_mut};
use crate::wind_interface;

use super::helpers::{
    arg, arg_string, array_len, define_hidden, define_prop, get_hidden, get_hidden_string,
    get_prop_named, global_value, install_symbol_data, install_symbol_method, is_array_value,
    iter_self, new_object_with_proto, proto_of_global, registry_get, registry_set, set_hidden,
    str_value, this_obj, to_bool, value_to_string,
};
use super::url::url_from_obj;

// URLSearchParams

pub(super) fn params_decode(text: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(text.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

pub(super) fn params_encode(pairs: &[(String, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        serializer.append_pair(k, v);
    }
    serializer.finish()
}

pub(super) fn params_from_obj(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, String)>, JsError> {
    let text = get_hidden_string(vm, host, obj, "__ks_params")?
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(params_decode(&text))
}

pub(super) fn sync_owner_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    encoded: &str,
) -> Result<(), JsError> {
    let owner = get_hidden(vm, host, obj, "__ks_owner")?;
    let Some(owner_id) = owner.as_object() else {
        return Ok(());
    };
    let Ok(mut url) = url_from_obj(vm, host, owner_id) else {
        return Ok(());
    };
    if encoded.is_empty() {
        url.set_query(None);
    } else {
        url.set_query(Some(encoded));
    }
    let text = str_value(vm, url.as_str());
    set_hidden(vm, host, owner_id, "__ks_url", text)?;
    Ok(())
}

pub(super) fn params_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    pairs: &[(String, String)],
) -> Result<(), JsError> {
    let encoded = params_encode(pairs);
    let value = str_value(vm, &encoded);
    set_hidden(vm, host, obj, "__ks_params", value)?;
    sync_owner_url(vm, host, obj, &encoded)
}

struct UrlSearchParamsBinding<'a> {
    ctx: BindingContext<'a>,
    this: Value,
}

impl<'a> UrlSearchParamsBinding<'a> {
    fn new(vm: &'a mut Vm, host: &'a mut dyn HostHooks<Vm>, this: Value) -> Self {
        Self {
            ctx: BindingContext::new(vm, host),
            this,
        }
    }
}

fn set_param_pairs(pairs: Vec<(String, String)>, name: &str, value: &str) -> Vec<(String, String)> {
    let mut replaced = false;
    let mut out = Vec::with_capacity(pairs.len() + 1);
    for (k, v) in pairs {
        if k == name {
            if !replaced {
                out.push((name.to_owned(), value.to_owned()));
                replaced = true;
            }
        } else {
            out.push((k, v));
        }
    }
    if !replaced {
        out.push((name.to_owned(), value.to_owned()));
    }
    out
}

#[allow(non_snake_case)]
impl UrlSearchParamsIdl for UrlSearchParamsBinding<'_> {
    fn size(&self) -> Result<u32, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = params_from_obj(vm, host, obj)?;
            Ok(pairs.len() as u32)
        })
    }

    fn append(&self, name: String, value: String) -> Result<(), JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let mut pairs = params_from_obj(vm, host, obj)?;
            pairs.push((name, value));
            params_store(vm, host, obj, &pairs)
        })
    }

    fn delete(&self, name: String, value: Option<String>) -> Result<(), JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let mut pairs = params_from_obj(vm, host, obj)?;
            pairs.retain(|(k, v)| !(*k == name && value.as_ref().is_none_or(|want| v == want)));
            params_store(vm, host, obj, &pairs)
        })
    }

    fn get(&self, name: String) -> Result<Option<String>, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = params_from_obj(vm, host, obj)?;
            for (k, v) in pairs {
                if k == name {
                    return Ok(Some(v));
                }
            }
            Ok(None)
        })
    }

    fn getAll(&self, name: String) -> Result<Vec<String>, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = params_from_obj(vm, host, obj)?;
            Ok(pairs
                .into_iter()
                .filter(|(k, _)| *k == name)
                .map(|(_, v)| v)
                .collect())
        })
    }

    fn has(&self, name: String, value: Option<String>) -> Result<bool, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = params_from_obj(vm, host, obj)?;
            Ok(pairs
                .iter()
                .any(|(k, v)| *k == name && value.as_ref().is_none_or(|want| v == want)))
        })
    }

    fn set(&self, name: String, value: String) -> Result<(), JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = params_from_obj(vm, host, obj)?;
            let out = set_param_pairs(pairs, &name, &value);
            params_store(vm, host, obj, &out)
        })
    }

    fn sort(&self) -> Result<(), JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let mut pairs = params_from_obj(vm, host, obj)?;
            pairs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            params_store(vm, host, obj, &pairs)
        })
    }

    fn toString(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let pairs = params_from_obj(vm, host, obj)?;
            Ok(params_encode(&pairs))
        })
    }
}

fn sequence_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<Vec<Value>>, JsError> {
    if is_array_value(vm, host, value) {
        let len = array_len(vm, host, value);
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            out.push(get_element(vm, host, value, Value::from_i32(i as i32))?);
        }
        return Ok(Some(out));
    }
    let Some(obj_id) = value.as_object() else {
        return Ok(None);
    };
    let symbol = global_value(vm, "Symbol");
    if !symbol.is_object() {
        return Ok(None);
    }
    let iterator_key = get_prop_named(vm, host, symbol, "iterator")?;
    let iter_fn = get_element(vm, host, Value::from_object(obj_id), iterator_key)?;
    if iter_fn.is_undefined() || iter_fn.is_null() {
        return Ok(None);
    }
    if !is_callable(vm, iter_fn) {
        return Err(type_error("Symbol.iterator is not callable"));
    }
    let iterator = vm.call_value(iter_fn, Value::from_object(obj_id), &[], host)?;
    let next_fn = get_prop_named(vm, host, iterator, "next")?;
    let mut out = Vec::new();
    loop {
        let step = vm.call_value(next_fn, iterator, &[], host)?;
        let done = get_prop_named(vm, host, step, "done")?;
        if to_bool(vm, done) {
            break;
        }
        out.push(get_prop_named(vm, host, step, "value")?);
    }
    Ok(Some(out))
}

pub(super) fn params_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "URLSearchParams")?;
    let obj = new_object_with_proto(vm, proto);
    let init = arg(args, 0);
    let mut pairs: Vec<(String, String)> = Vec::new();
    if init.is_object() {
        if let Some(items) = sequence_values(vm, host, init)? {
            for item in items {
                let vals = sequence_values(vm, host, item)?
                    .ok_or_else(|| type_error("URLSearchParams pair is not iterable"))?;
                if vals.len() != 2 {
                    return Err(type_error("URLSearchParams pair must have length 2"));
                }
                let key = value_to_string(vm, host, vals[0])?;
                let value = value_to_string(vm, host, vals[1])?;
                pairs.push((key, value));
            }
        } else if let Some(init_id) = init.as_object() {
            let dom_exception_proto = proto_of_global(vm, host, "DOMException")?;
            let dom_exception_ctor = global_value(vm, "DOMException").as_object();
            let is_dom_exception_proto = dom_exception_proto == Some(init_id)
                || (dom_exception_ctor.is_some()
                    && get_prop_named(vm, host, init, "constructor")?.as_object()
                        == dom_exception_ctor
                    && !is_callable(vm, init));
            if is_dom_exception_proto {
                return Err(type_error("Illegal invocation"));
            }
            let keys = own_enumerable_keys(vm, host, init)?;
            for key_val in keys {
                let value = get_element(vm, host, init, key_val)?;
                let key = value_to_string(vm, host, key_val)?;
                let value_text = value_to_string(vm, host, value)?;
                if let Some(existing) = pairs.iter_mut().find(|(k, _)| *k == key) {
                    existing.1 = value_text;
                } else {
                    pairs.push((key, value_text));
                }
            }
        }
    } else if !init.is_undefined() && !init.is_null() {
        let text = value_to_string(vm, host, init)?;
        let trimmed = text.strip_prefix('?').unwrap_or(&text);
        pairs = params_decode(trimmed);
    }
    let encoded = params_encode(&pairs);
    let value = str_value(vm, &encoded);
    define_hidden(vm, host, obj, "__ks_params", value);
    define_hidden(vm, host, obj, "__ks_owner", Value::NULL);
    Ok(Value::from_object(obj))
}

pub(super) fn params_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let value = {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::get(&binding, name)?
    };
    value.into_js(vm, host)
}

pub(super) fn params_get_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let values = {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::getAll(&binding, name)?
    };
    let items: Vec<Value> = values.iter().map(|v| str_value(vm, v)).collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn optional_value_filter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Option<String>, JsError> {
    let value = arg(args, 1);
    if value.is_undefined() {
        return Ok(None);
    }
    Ok(Some(value_to_string(vm, host, value)?))
}

pub(super) fn params_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let value_filter = optional_value_filter(vm, host, args)?;
    let found = {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::has(&binding, name, value_filter)?
    };
    found.into_js(vm, host)
}

pub(super) fn params_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let value = arg_string(vm, host, args, 1)?;
    {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::append(&binding, name, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn params_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let value_filter = optional_value_filter(vm, host, args)?;
    {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::delete(&binding, name, value_filter)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn params_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_string(vm, host, args, 0)?;
    let value = arg_string(vm, host, args, 1)?;
    {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::set(&binding, name, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn params_sort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::sort(&binding)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn params_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(type_error("callback is not a function"));
    }
    let this_arg = arg(args, 1);
    let mut encoded = get_hidden_string(vm, host, obj, "__ks_params")?
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let mut pairs = params_decode(&encoded);
    let mut index = 0usize;
    loop {
        let current = get_hidden_string(vm, host, obj, "__ks_params")?
            .ok_or_else(|| type_error("Illegal invocation"))?;
        if current != encoded {
            encoded = current;
            pairs = params_decode(&encoded);
        }
        if index >= pairs.len() {
            break;
        }
        let (k, v) = pairs[index].clone();
        let key_val = str_value(vm, &k);
        let value_val = str_value(vm, &v);
        vm.call_value(callback, this_arg, &[value_val, key_val, this], host)?;
        index += 1;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn params_iter_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let target_val = get_hidden(vm, host, obj, "__ks_iter_params")?;
    let kind = get_hidden(vm, host, obj, "__ks_iter_kind")?
        .as_i32()
        .unwrap_or(2);
    let idx = get_hidden(vm, host, obj, "__ks_iter_index")?
        .as_i32()
        .unwrap_or(0);
    let result = {
        let __p = vm.intrinsics.object_proto;
        new_object_with_proto(vm, __p)
    };
    let Some(target) = target_val.as_object() else {
        define_prop(vm, host, result, "value", Value::UNDEFINED);
        define_prop(vm, host, result, "done", Value::TRUE);
        return Ok(Value::from_object(result));
    };
    let pairs = params_from_obj(vm, host, target)?;
    if idx < 0 || (idx as usize) >= pairs.len() {
        define_prop(vm, host, result, "value", Value::UNDEFINED);
        define_prop(vm, host, result, "done", Value::TRUE);
        return Ok(Value::from_object(result));
    }
    let (k, v) = &pairs[idx as usize];
    set_hidden(vm, host, obj, "__ks_iter_index", Value::from_i32(idx + 1))?;
    let value = match kind {
        0 => str_value(vm, k),
        1 => str_value(vm, v),
        _ => {
            let key_val = str_value(vm, k);
            let value_val = str_value(vm, v);
            make_js_array(vm, host, &[key_val, value_val], None)
        }
    };
    define_prop(vm, host, result, "value", value);
    define_prop(vm, host, result, "done", Value::FALSE);
    Ok(Value::from_object(result))
}

pub(super) fn params_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    if get_hidden_string(vm, host, obj, "__ks_params")?.is_none() {
        return Err(type_error("Illegal invocation"));
    }
    let Some(iter_proto) = registry_get(vm, host, "paramsIterProto")?.as_object() else {
        return Err(type_error("URLSearchParams iterator prototype missing"));
    };
    let iter = new_object_with_proto(vm, Some(iter_proto));
    define_hidden(vm, host, iter, "__ks_iter_params", Value::from_object(obj));
    define_hidden(vm, host, iter, "__ks_iter_kind", Value::from_i32(kind));
    define_hidden(vm, host, iter, "__ks_iter_index", Value::from_i32(0));
    Ok(Value::from_object(iter))
}

pub(super) fn params_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    params_iterator(vm, host, this, 0)
}

pub(super) fn params_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    params_iterator(vm, host, this, 1)
}

pub(super) fn params_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    params_iterator(vm, host, this, 2)
}

pub(super) fn params_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::toString(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn params_size_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlSearchParamsBinding::new(vm, host, this);
        <UrlSearchParamsBinding as UrlSearchParamsIdl>::size(&binding)?
    };
    value.into_js(vm, host)
}

wind_interface! {
    fn install_url_search_params_proto(vm, host, proto) {
        ctor "URLSearchParams" => params_ctor;
        method "get" => params_get;
        method "getAll" => params_get_all;
        method "has" => params_has;
        method "append" => params_append;
        method "delete" => params_delete;
        method "set" => params_set;
        method "sort" => params_sort;
        method "forEach" => params_for_each;
        method "keys" => params_keys;
        method "values" => params_values;
        method "entries" => params_entries;
        method "toString" => params_to_string;
    }
}

wind_interface! {
    fn install_params_size(vm, host, proto) {
        readonly "size" => params_size_getter;
    }
}

wind_interface! {
    fn install_params_iter_proto(vm, host, proto) {
        method "next" => params_iter_next;
    }
}

pub(super) fn install_url_search_params(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.url_search_params = Some(proto));
    install_url_search_params_proto(vm, host, proto);
    // WebIDL iterable: [Symbol.iterator] is the same function object as entries().
    if let Ok(entries_fn) = get_prop_named(vm, host, Value::from_object(proto), "entries") {
        install_symbol_data(vm, host, proto, "iterator", entries_fn);
    }
    let params_tag = str_value(vm, "URLSearchParams");
    install_symbol_data(vm, host, proto, "toStringTag", params_tag);
    install_params_size(vm, host, proto);

    let iter_proto = make_proto(vm, None);
    install_params_iter_proto(vm, host, iter_proto);
    install_symbol_method(vm, host, iter_proto, "iterator", iter_self);
    let iter_tag = str_value(vm, "URLSearchParams Iterator");
    install_symbol_data(vm, host, iter_proto, "toStringTag", iter_tag);
    let _ = registry_set(vm, host, "paramsIterProto", Value::from_object(iter_proto));
}
