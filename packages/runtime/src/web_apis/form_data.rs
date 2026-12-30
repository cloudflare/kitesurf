// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `FormData` implementation and prototype installer.

use markup5ever::LocalName;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, is_callable};

use crate::state::{install_ctor, install_method, make_js_array, make_proto, type_error, with_state};
use crate::traits::{WaveElement, WaveNode, WavePage};

use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, define_prop, define_str_prop, get_hidden,
    get_prop_named, get_prop_str, global_value, install_symbol_method, make_iterator,
    new_object_with_proto, proto_of_global, set_hidden, str_value, this_obj, unwrap_node_arg,
    value_to_string,
};

// FormData

pub(super) fn form_entries(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Vec<(String, Value)>, JsError> {
    let array = get_hidden(vm, host, obj, "__ks_entries")?;
    if !array.is_object() {
        return Ok(Vec::new());
    }
    let len = array_len(vm, host, array);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let pair = get_element(vm, host, array, Value::from_i32(i as i32))?;
        let name_val = get_element(vm, host, pair, Value::from_i32(0))?;
        let value = get_element(vm, host, pair, Value::from_i32(1))?;
        let name = value_to_string(vm, host, name_val)?;
        out.push((name, value));
    }
    Ok(out)
}

pub(super) fn form_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    entries: &[(String, Value)],
) -> Result<(), JsError> {
    let mut pairs = Vec::with_capacity(entries.len());
    for (name, value) in entries {
        let name_val = str_value(vm, name);
        let pair = make_js_array(vm, host, &[name_val, *value], None);
        pairs.push(pair);
    }
    let array = make_js_array(vm, host, &pairs, None);
    set_hidden(vm, host, obj, "__ks_entries", array)
}

fn patch_page_globals(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if crate::state::private_global(vm, "__ks_form_globals_patched").is_some() {
        return;
    }
    crate::state::declare_private_global(vm, "__ks_form_globals_patched", Value::TRUE);
    let script = r#"
(function(){
  var O = globalThis.Date;
  if (O) {
    function D() {
      var a = arguments;
      if (!(this instanceof D)) return new O(D.now()).toString();
      if (a.length === 0) return new O(D.now());
      if (a.length === 1) return new O(a[0]);
      if (a.length === 2) return new O(a[0], a[1]);
      if (a.length === 3) return new O(a[0], a[1], a[2]);
      if (a.length === 4) return new O(a[0], a[1], a[2], a[3]);
      if (a.length === 5) return new O(a[0], a[1], a[2], a[3], a[4]);
      if (a.length === 6) return new O(a[0], a[1], a[2], a[3], a[4], a[5]);
      return new O(a[0], a[1], a[2], a[3], a[4], a[5], a[6]);
    }
    D.prototype = O.prototype;
    D.now = function(){ return O.now.apply(O, arguments); };
    D.parse = O.parse;
    D.UTC = O.UTC;
    try { Object.defineProperty(D, "name", { value: "Date", configurable: true }); } catch (e) {}
    globalThis.Date = D;
  }
  var F = globalThis.File;
  if (F) {
    function F2(parts, name, options) {
      var opts = options;
      if (opts === undefined || opts === null) {
        opts = { lastModified: Date.now() };
      } else if (typeof opts === "object" && opts.lastModified === undefined) {
        var copy = {};
        if (opts.type !== undefined) copy.type = opts.type;
        copy.lastModified = Date.now();
        opts = copy;
      }
      return new F(parts, name, opts);
    }
    F2.prototype = F.prototype;
    try { Object.defineProperty(F2, "name", { value: "File", configurable: true }); } catch (e) {}
    globalThis.File = F2;
  }
})()
"#;
    let _ = vm.eval_source_named(host, script, Some("<ks-formdata>"));
}

fn now_ms(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> f64 {
    let date = global_value(vm, "Date");
    if date.is_object()
        && let Ok(now_fn) = get_prop_named(vm, host, date, "now")
        && let Ok(value) = vm.call_value(now_fn, date, &[], host)
        && let Some(ms) = value.as_f64()
    {
        return ms;
    }
    0.0
}

fn ensure_file_ctor_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let ctor = global_value(vm, "File");
    if let Some(ctor_id) = ctor.as_object()
        && get_prop_str(vm, host, ctor, "name") != "File"
    {
        define_str_prop(vm, host, ctor_id, "name", "File");
    }
}

fn blob_to_file(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, blob: Value) -> Result<Value, JsError> {
    ensure_file_ctor_name(vm, host);
    let proto = proto_of_global(vm, host, "File")?
        .ok_or_else(|| type_error("File constructor is unavailable"))?;
    let obj = new_object_with_proto(vm, Some(proto));
    let content_type = get_prop_str(vm, host, blob, "type");
    let last_modified = now_ms(vm, host);
    define_str_prop(vm, host, obj, "name", "blob");
    define_prop(
        vm,
        host,
        obj,
        "lastModified",
        Value::from_number(last_modified),
    );
    define_str_prop(vm, host, obj, "type", &content_type);
    let size = get_prop_named(vm, host, blob, "size")?;
    define_prop(vm, host, obj, "size", size);
    if let Some(blob_id) = blob.as_object() {
        let data = get_hidden(vm, host, blob_id, "__ks_blob_bytes")?;
        define_hidden(vm, host, obj, "__ks_blob_bytes", data);
    }
    Ok(Value::from_object(obj))
}

fn refile_file(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    file: Value,
    filename: &str,
) -> Result<Value, JsError> {
    ensure_file_ctor_name(vm, host);
    let proto = proto_of_global(vm, host, "File")?
        .ok_or_else(|| type_error("File constructor is unavailable"))?;
    let obj = new_object_with_proto(vm, Some(proto));
    let content_type = get_prop_str(vm, host, file, "type");
    define_str_prop(vm, host, obj, "name", filename);
    let last_modified = get_prop_named(vm, host, file, "lastModified")?;
    define_prop(vm, host, obj, "lastModified", last_modified);
    define_str_prop(vm, host, obj, "type", &content_type);
    let size = get_prop_named(vm, host, file, "size")?;
    define_prop(vm, host, obj, "size", size);
    if let Some(file_id) = file.as_object() {
        let data = get_hidden(vm, host, file_id, "__ks_blob_bytes")?;
        define_hidden(vm, host, obj, "__ks_blob_bytes", data);
    }
    Ok(Value::from_object(obj))
}

pub(super) fn form_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg(args, 1);
    let filename_arg = arg(args, 2);
    let has_filename = args.len() >= 3 && !filename_arg.is_undefined();
    let Some(value_id) = value.as_object() else {
        if has_filename {
            return Err(type_error("The value argument must be a Blob"));
        }
        let text = value_to_string(vm, host, value)?;
        return Ok(str_value(vm, &text));
    };
    let blob_bytes = get_hidden(vm, host, value_id, "__ks_blob_bytes")?;
    if blob_bytes.as_object().is_none() {
        if has_filename {
            return Err(type_error("The value argument must be a Blob"));
        }
        let text = value_to_string(vm, host, value)?;
        return Ok(str_value(vm, &text));
    }
    let existing_name = get_prop_named(vm, host, value, "name")?;
    let is_file = existing_name.is_string();
    if is_file && !has_filename {
        return Ok(value);
    }
    let filename = if has_filename {
        value_to_string(vm, host, filename_arg)?
    } else {
        "blob".to_owned()
    };
    if is_file {
        return refile_file(vm, host, value, &filename);
    }
    let file = blob_to_file(vm, host, value)?;
    if has_filename && let Some(file_id) = file.as_object() {
        define_str_prop(vm, host, file_id, "name", &filename);
    }
    Ok(file)
}

fn form_attr(page: &WavePage, node: wave_dom::NodeId, name: &str) -> Option<String> {
    let local = LocalName::from(name);
    page.get_attribute(node, &local).map(|(_, v)| v.to_owned())
}

fn form_input_value(page: &WavePage, node: wave_dom::NodeId) -> Option<String> {
    let ty = form_attr(page, node, "type").unwrap_or_else(|| "text".to_owned());
    let ty = ty.to_ascii_lowercase();
    if matches!(
        ty.as_str(),
        "submit" | "button" | "reset" | "image" | "file"
    ) {
        return None;
    }
    if (ty == "checkbox" || ty == "radio") && !page.input_checked(node) {
        return None;
    }
    Some(page.input_value(node))
}

fn form_select_values(page: &WavePage, node: wave_dom::NodeId) -> Vec<String> {
    let options = page.get_elements_by_tag_name(node, "option");
    let multiple = page.has_attribute(node, &LocalName::from("multiple"));
    let mut out = Vec::new();
    if multiple {
        for option in &options {
            if page.has_attribute(*option, &LocalName::from("selected")) {
                let value =
                    form_attr(page, *option, "value").unwrap_or_else(|| page.text_content(*option));
                out.push(value);
            }
        }
        return out;
    }
    let chosen = options
        .iter()
        .find(|&&option| page.has_attribute(option, &LocalName::from("selected")))
        .copied()
        .or_else(|| options.first().copied());
    if let Some(option) = chosen {
        let disabled = page.has_attribute(option, &LocalName::from("disabled"));
        if !disabled {
            let value =
                form_attr(page, option, "value").unwrap_or_else(|| page.text_content(option));
            out.push(value);
        }
    }
    out
}

fn form_control_strings(page: &WavePage, node: wave_dom::NodeId, tag: &str) -> Vec<String> {
    match tag {
        "input" => form_input_value(page, node).into_iter().collect(),
        "textarea" => {
            let value = page.input_value(node);
            vec![value.replace("\r\n", "\n").replace('\r', "\n")]
        }
        "select" => form_select_values(page, node),
        _ => Vec::new(),
    }
}

fn collect_form_entries(vm: &mut Vm, form_value: Value) -> Result<Vec<(String, Value)>, JsError> {
    let form = unwrap_node_arg(vm, form_value)?;
    let is_form = with_state(|s| {
        s.page.local_name(form).is_some_and(|name| {
            let s: &str = name.as_ref();
            s == "form"
        })
    });
    if !is_form {
        return Err(type_error("The argument is not an HTMLFormElement"));
    }
    let disabled_sets = with_state(|s| {
        s.page
            .get_elements_by_tag_name(form, "fieldset")
            .into_iter()
            .filter(|&node| s.page.has_attribute(node, &LocalName::from("disabled")))
            .collect::<Vec<_>>()
    });
    let controls = with_state(|s| {
        let mut nodes = Vec::new();
        for tag in ["input", "textarea", "select"] {
            nodes.extend(s.page.get_elements_by_tag_name(form, tag));
        }
        nodes
    });
    let mut entries = Vec::new();
    for node in controls {
        let disabled = with_state(|s| {
            let attr = s.page.has_attribute(node, &LocalName::from("disabled"));
            let in_set = disabled_sets
                .iter()
                .any(|&set| s.page.doc.is_descendant_of(node, set, true));
            attr || in_set
        });
        if disabled {
            continue;
        }
        let Some(name) = with_state(|s| form_attr(&s.page, node, "name")) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let tag = with_state(|s| {
            s.page
                .local_name(node)
                .map(|n| {
                    let s: &str = n.as_ref();
                    s.to_owned()
                })
                .unwrap_or_default()
        });
        let values = with_state(|s| form_control_strings(&s.page, node, &tag));
        for value in values {
            entries.push((name.clone(), str_value(vm, &value)));
        }
    }
    Ok(entries)
}

pub(super) fn formdata_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    patch_page_globals(vm, host);
    let proto = proto_of_global(vm, host, "FormData")?;
    let obj = new_object_with_proto(vm, proto);
    let form = arg(args, 0);
    let entries = if form.is_undefined() || form.is_null() {
        Vec::new()
    } else {
        collect_form_entries(vm, form)?
    };
    form_store(vm, host, obj, &entries)?;
    Ok(Value::from_object(obj))
}

pub(super) fn formdata_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value = form_value(vm, host, args)?;
    let mut entries = form_entries(vm, host, obj)?;
    entries.push((name, value));
    form_store(vm, host, obj, &entries)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn formdata_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let value = form_value(vm, host, args)?;
    let entries = form_entries(vm, host, obj)?;
    let mut out = Vec::with_capacity(entries.len() + 1);
    let mut inserted = false;
    for (k, v) in entries {
        if k == name {
            if !inserted {
                out.push((name.clone(), value));
                inserted = true;
            }
        } else {
            out.push((k, v));
        }
    }
    if !inserted {
        out.push((name, value));
    }
    form_store(vm, host, obj, &out)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn formdata_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let mut entries = form_entries(vm, host, obj)?;
    entries.retain(|(k, _)| *k != name);
    form_store(vm, host, obj, &entries)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn formdata_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    for (k, v) in entries {
        if k == name {
            return Ok(v);
        }
    }
    Ok(Value::NULL)
}

pub(super) fn formdata_get_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    let items: Vec<Value> = entries
        .into_iter()
        .filter(|(k, _)| *k == name)
        .map(|(_, v)| v)
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn formdata_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?;
    let entries = form_entries(vm, host, obj)?;
    Ok(bool_val(entries.iter().any(|(k, _)| *k == name)))
}

pub(super) fn formdata_for_each(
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
    let entries = form_entries(vm, host, obj)?;
    for (k, v) in entries {
        let key_val = str_value(vm, &k);
        vm.call_value(callback, this_arg, &[v, key_val, this], host)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn formdata_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: i32,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let entries = form_entries(vm, host, obj)?;
    let mut items = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let key_val = str_value(vm, &k);
        match kind {
            0 => items.push(key_val),
            1 => items.push(v),
            _ => {
                let pair = make_js_array(vm, host, &[key_val, v], None);
                items.push(pair);
            }
        }
    }
    make_iterator(vm, host, items)
}

pub(super) fn formdata_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 0)
}

pub(super) fn formdata_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 1)
}

pub(super) fn formdata_entries_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    formdata_iterator(vm, host, this, 2)
}

pub(super) fn install_form_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    patch_page_globals(vm, host);
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "FormData", proto, formdata_ctor);
    install_method(vm, host, proto, "append", formdata_append);
    install_method(vm, host, proto, "set", formdata_set);
    install_method(vm, host, proto, "delete", formdata_delete);
    install_method(vm, host, proto, "get", formdata_get);
    install_method(vm, host, proto, "getAll", formdata_get_all);
    install_method(vm, host, proto, "has", formdata_has);
    install_method(vm, host, proto, "forEach", formdata_for_each);
    install_method(vm, host, proto, "keys", formdata_keys);
    install_method(vm, host, proto, "values", formdata_values);
    install_method(vm, host, proto, "entries", formdata_entries_iter);
    install_symbol_method(vm, host, proto, "iterator", formdata_entries_iter);
}
