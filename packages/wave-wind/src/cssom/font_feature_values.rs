// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSFontFeatureValuesRule maps and CSSNamespaceRule accessors.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{make_js_array, type_error};
use crate::strings::intern_js_str;

use super::helpers::{
    alloc_ordinary, arg_str, get_hidden_value, get_prop_named, global_ctor_proto, hidden_text,
    install_hidden,
};
use super::rule_methods::update_sheet_rule_text;
use super::rule_text::{
    at_keyword, at_rule_prelude, parse_namespace_rule, rule_body, split_top_level_rules,
};

fn ffv_family(text: &str) -> String {
    let prelude = at_rule_prelude(text);
    let trimmed = prelude.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    unquoted.to_owned()
}

fn parse_ffv_blocks(text: &str) -> Vec<(String, Vec<(String, Vec<u32>)>)> {
    let mut blocks: Vec<(String, Vec<(String, Vec<u32>)>)> = Vec::new();
    for inner in split_top_level_rules(rule_body(text)) {
        let Some(kind) = at_keyword(&inner) else {
            continue;
        };
        let mut entries = Vec::new();
        for decl in rule_body(&inner).split(';') {
            let decl = decl.trim();
            if decl.is_empty() {
                continue;
            }
            let Some((name, values)) = decl.split_once(':') else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            let nums: Vec<u32> = values
                .split_ascii_whitespace()
                .filter_map(|value| value.parse::<u32>().ok())
                .collect();
            if nums.is_empty() {
                continue;
            }
            entries.push((name.to_owned(), nums));
        }
        if let Some(slot) = blocks.iter_mut().find(|(key, _)| *key == kind) {
            slot.1 = entries;
        } else {
            blocks.push((kind, entries));
        }
    }
    blocks
}

fn serialize_ffv_family(name: &str) -> String {
    let needs_quote = name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if needs_quote {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_owned()
    }
}

fn serialize_ffv_rule(family: &str, blocks: &[(String, Vec<(String, Vec<u32>)>)]) -> String {
    let mut out = String::from("@font-feature-values ");
    out.push_str(&serialize_ffv_family(family));
    out.push_str(" {");
    for (kind, entries) in blocks {
        if entries.is_empty() {
            continue;
        }
        out.push_str(" @");
        out.push_str(kind);
        out.push_str(" {");
        for (name, nums) in entries {
            out.push(' ');
            out.push_str(name);
            out.push(':');
            for n in nums {
                out.push(' ');
                out.push_str(&n.to_string());
            }
            out.push(';');
        }
        out.push_str(" }");
    }
    out.push_str(" }");
    out
}

fn ffv_number(value: Value) -> Option<u32> {
    if let Some(n) = value.as_i32() {
        return u32::try_from(n).ok();
    }
    value
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as u32)
}

fn ffv_value_numbers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<u32> {
    if let Some(n) = ffv_number(value) {
        return vec![n];
    }
    if value.is_object()
        && let Ok(len_val) = get_prop_named(vm, host, value, "length")
    {
        let len = len_val
            .as_i32()
            .or_else(|| len_val.as_f64().map(|f| f as i32))
            .unwrap_or(0)
            .max(0);
        let mut out = Vec::with_capacity(len as usize);
        for index in 0..len {
            if let Ok(item) = get_prop_named(vm, host, value, &index.to_string())
                && let Some(n) = ffv_number(item)
            {
                out.push(n);
            }
        }
        return out;
    }
    Vec::new()
}

fn ffv_map_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(ObjectId, String), JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule = get_hidden_value(vm, host, obj, "__ks_ffv_rule");
    let rule_obj = rule
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let kind = hidden_text(vm, host, obj, "__ks_ffv_kind");
    Ok((rule_obj, kind))
}

fn ffv_rule_map(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: &str,
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let proto =
        global_ctor_proto(vm, host, "CSSFontFeatureValuesMap").or(vm.intrinsics.object_proto);
    let map = alloc_ordinary(vm, proto);
    install_hidden(vm, host, map, "__ks_ffv_rule", Value::from_object(obj));
    let kind_val = intern_js_str(vm, kind);
    install_hidden(vm, host, map, "__ks_ffv_kind", kind_val);
    Ok(Value::from_object(map))
}

fn ffv_mutate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    mutate: impl FnOnce(&mut Vec<(String, Vec<u32>)>),
) -> Result<(), JsError> {
    let (rule_obj, kind) = ffv_map_target(vm, host, this)?;
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let family = ffv_family(&text);
    let mut blocks = parse_ffv_blocks(&text);
    if !blocks.iter().any(|(key, _)| *key == kind) {
        blocks.push((kind.clone(), Vec::new()));
    }
    let entries = &mut blocks
        .iter_mut()
        .find(|(key, _)| *key == kind)
        .expect("block present")
        .1;
    mutate(entries);
    let new_text = serialize_ffv_rule(&family, &blocks);
    update_sheet_rule_text(vm, host, rule_obj, &new_text)
}

pub(super) fn js_ffv_family_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let family = ffv_family(&text);
    Ok(intern_js_str(vm, &family))
}

pub(super) fn js_ffv_family_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let family = arg_str(vm, args, 0);
    let text = hidden_text(vm, host, obj, "__ks_text");
    let blocks = parse_ffv_blocks(&text);
    let new_text = serialize_ffv_rule(&family, &blocks);
    update_sheet_rule_text(vm, host, obj, &new_text)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_ffv_annotation_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "annotation")
}

pub(super) fn js_ffv_ornaments_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "ornaments")
}

pub(super) fn js_ffv_stylistic_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "stylistic")
}

pub(super) fn js_ffv_styleset_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "styleset")
}

pub(super) fn js_ffv_character_variant_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "character-variant")
}

pub(super) fn js_ffv_swash_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "swash")
}

pub(super) fn js_ffv_map_size_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (rule_obj, kind) = ffv_map_target(vm, host, this)?;
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let blocks = parse_ffv_blocks(&text);
    let size = blocks
        .iter()
        .find(|(key, _)| *key == kind)
        .map(|(_, entries)| entries.len())
        .unwrap_or(0);
    Ok(Value::from_i32(size as i32))
}

pub(super) fn js_ffv_map_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (rule_obj, kind) = ffv_map_target(vm, host, this)?;
    let name = arg_str(vm, args, 0);
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let blocks = parse_ffv_blocks(&text);
    let numbers = blocks
        .iter()
        .find(|(key, _)| *key == kind)
        .and_then(|(_, entries)| entries.iter().find(|(entry, _)| *entry == name))
        .map(|(_, nums)| nums.clone());
    let Some(numbers) = numbers else {
        return Ok(Value::UNDEFINED);
    };
    let items: Vec<Value> = numbers
        .iter()
        .map(|n| Value::from_number(f64::from(*n)))
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn js_ffv_map_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (rule_obj, kind) = ffv_map_target(vm, host, this)?;
    let name = arg_str(vm, args, 0);
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let blocks = parse_ffv_blocks(&text);
    let has = blocks
        .iter()
        .find(|(key, _)| *key == kind)
        .is_some_and(|(_, entries)| entries.iter().any(|(entry, _)| *entry == name));
    Ok(if has { Value::TRUE } else { Value::FALSE })
}

pub(super) fn js_ffv_map_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_str(vm, args, 0);
    let value = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let numbers = ffv_value_numbers(vm, host, value);
    if name.is_empty() || numbers.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    ffv_mutate(vm, host, this, |entries| {
        if let Some(slot) = entries.iter_mut().find(|(entry, _)| *entry == name) {
            slot.1 = numbers;
        } else {
            entries.push((name, numbers));
        }
    })?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_ffv_map_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_str(vm, args, 0);
    ffv_mutate(vm, host, this, |entries| {
        entries.retain(|(entry, _)| *entry != name);
    })?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_ffv_map_clear(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_mutate(vm, host, this, |entries| entries.clear())?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_namespace_prefix_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let prefix = parse_namespace_rule(&text)
        .and_then(|(prefix, _)| prefix)
        .unwrap_or_default();
    Ok(intern_js_str(vm, &prefix))
}

pub(super) fn js_namespace_uri_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let uri = parse_namespace_rule(&text)
        .map(|(_, uri)| uri)
        .unwrap_or_default();
    Ok(intern_js_str(vm, &uri))
}
