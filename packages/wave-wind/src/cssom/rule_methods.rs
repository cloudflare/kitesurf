// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSRule native methods for style, condition, grouping, keyframes and rule text updates.

use cssparser::ToCss;
use wind::HostHandle;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{type_error, with_state, with_state_mut};
use crate::strings::intern_js_str;

use super::helpers::{
    COMPUTED_CORE_PROPS, arg_i32, arg_str, array_iterator, get_hidden_value, hidden_text,
    install_hidden, style_target, throw_dom_exception,
};
use super::inline_style::{decl_id_name, inline_set_css_text, style_attr_text};
use super::rule_text::{
    at_keyword, at_rule_prelude, container_fields, is_valid_css_rule, keyframes_name,
    normalize_css_text, parse_namespace_rule, rule_body, rule_prelude, serialize_keyframes_name,
    split_top_level_rules,
};
use super::rules::{
    normalized_sheet_rules, refresh_style_element_text, sheet_namespaces, sheet_owner,
    style_decl_for_rule, sync_rule_children, sync_rule_from_style_node, sync_sheet_rule_list,
    write_sheet_rules,
};

pub(super) fn js_style_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    let length = if computed {
        COMPUTED_CORE_PROPS.len() as u32
    } else {
        with_state_mut(|s| {
            s.page
                .doc
                .read_inline_style(node, |block| block.len() as u32)
                .unwrap_or(0)
        })
    };
    let mut items = Vec::with_capacity(length as usize);
    for index in 0..length {
        let name = if computed {
            COMPUTED_CORE_PROPS
                .get(index as usize)
                .map(|prop| (*prop).to_owned())
        } else {
            with_state_mut(|s| {
                s.page
                    .doc
                    .read_inline_style(node, |block| {
                        block
                            .declarations()
                            .get(index as usize)
                            .map(|declaration| decl_id_name(declaration.id()))
                    })
                    .flatten()
            })
        };
        if let Some(name) = name {
            items.push(intern_js_str(vm, &name));
        }
    }
    array_iterator(vm, host, &items, "values")
}

pub(super) fn js_rule_type_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_type = get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    Ok(Value::from_i32(rule_type))
}

pub(super) fn js_rule_css_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_type = get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    let text = hidden_text(vm, host, obj, "__ks_text");
    let out = match rule_type {
        10 => match parse_namespace_rule(&text) {
            Some((prefix, uri)) => {
                let mut out = String::from("@namespace ");
                if let Some(prefix) = prefix {
                    out.push_str(&prefix);
                    out.push(' ');
                }
                out.push_str("url(\"");
                out.push_str(&uri);
                out.push_str("\");");
                out
            }
            None => text,
        },
        7 => {
            let name = hidden_text(vm, host, obj, "__ks_name");
            let inner = split_top_level_rules(rule_body(&text));
            let serialized_name = serialize_keyframes_name(&name);
            if inner.is_empty() {
                format!("@keyframes {serialized_name} {{}}")
            } else {
                format!("@keyframes {serialized_name} {{ {} }}", inner.join(" "))
            }
        }
        _ => text,
    };
    Ok(intern_js_str(vm, &out))
}

pub(super) fn js_rule_parent_rule_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let value = get_hidden_value(vm, host, obj, "__ks_parent_rule");
    if value.is_nullish() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

pub(super) fn js_rule_parent_style_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let value = get_hidden_value(vm, host, obj, "__ks_parent_sheet");
    if value.is_nullish() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

fn parse_and_normalize_selector(selector: &str, h: Option<HostHandle>) -> Option<String> {
    let (default_ns, prefixes) = match h {
        Some(handle) => with_state(|s| sheet_namespaces(&s, handle)),
        None => (None, Vec::new()),
    };
    with_state(|s| {
        let parsed = if prefixes.is_empty() && default_ns.is_none() {
            s.page.doc.try_parse_selector_list(selector)
        } else {
            s.page.doc.try_parse_selector_list_with_namespaces(
                selector,
                default_ns.as_deref(),
                &prefixes,
            )
        };
        parsed.ok().and_then(|list| {
            let mut out = String::new();
            if list.to_css(&mut out).is_ok() && !out.trim().is_empty() {
                Some(out.trim().to_owned())
            } else {
                None
            }
        })
    })
}

pub(super) fn update_sheet_rule_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    rule_obj: ObjectId,
    new_text: &str,
) -> Result<(), JsError> {
    let text_val = intern_js_str(vm, new_text);
    install_hidden(vm, host, rule_obj, "__ks_text", text_val);
    let raw_h = get_hidden_value(vm, host, rule_obj, "__ks_sheet_h")
        .as_i32()
        .unwrap_or(-1);
    let sheet_index = get_hidden_value(vm, host, rule_obj, "__ks_sheet_index")
        .as_i32()
        .unwrap_or(-1);
    if raw_h >= 0 && sheet_index >= 0 {
        let handle = HostHandle::new(raw_h as u32);
        let (rules, owner) = with_state(|s| {
            let mut rules = normalized_sheet_rules(s, handle);
            let idx = sheet_index as usize;
            if idx < rules.len() {
                rules[idx] = new_text.to_owned();
            }
            (rules, sheet_owner(s, handle))
        });
        with_state_mut(|s| {
            write_sheet_rules(s, handle, rules.clone());
            refresh_style_element_text(s, owner, &rules);
        });
        let parent_sheet = get_hidden_value(vm, host, rule_obj, "__ks_parent_sheet");
        let _ = sync_sheet_rule_list(vm, host, handle, parent_sheet);
    }
    Ok(())
}

pub(super) fn js_style_rule_selector_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let selector = rule_prelude(&text).to_owned();
    Ok(intern_js_str(vm, &selector))
}

pub(super) fn js_style_rule_selector_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let selector = arg_str(vm, args, 0);
    let raw_h = get_hidden_value(vm, host, obj, "__ks_sheet_h")
        .as_i32()
        .unwrap_or(-1);
    let handle = if raw_h >= 0 {
        Some(HostHandle::new(raw_h as u32))
    } else {
        None
    };
    let Some(new_selector) = parse_and_normalize_selector(&selector, handle) else {
        return Ok(Value::UNDEFINED);
    };
    let old_text = hidden_text(vm, host, obj, "__ks_text");
    let new_text = match old_text.find('{') {
        Some(open) => format!("{} {}", new_selector, old_text[open..].trim_start()),
        None => new_selector,
    };
    update_sheet_rule_text(vm, host, obj, &new_text)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_style_rule_style_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    style_decl_for_rule(vm, host, obj)
}

pub(super) fn js_style_rule_style_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let style = style_decl_for_rule(vm, host, obj)?;
    let (node, computed) = style_target(vm, style)?;
    if computed {
        return Ok(Value::UNDEFINED);
    }
    let text = arg_str(vm, args, 0);
    let old = with_state(|s| style_attr_text(&s.page, node));
    let changed = with_state_mut(|s| inline_set_css_text(&mut s.page, node, &text));
    if changed {
        crate::observers::notify_attribute(node, "style", old);
    }
    sync_rule_from_style_node(vm, host, node);
    Ok(Value::UNDEFINED)
}

pub(super) fn js_condition_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_type = get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    let text = hidden_text(vm, host, obj, "__ks_text");
    let out = if rule_type == 28 {
        let (name, query) = container_fields(&text);
        if name.is_empty() {
            query
        } else {
            format!("{name} {query}")
        }
    } else {
        at_rule_prelude(&text)
    };
    Ok(intern_js_str(vm, &out))
}

pub(super) fn js_condition_text_set(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn js_container_name_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let (name, _) = container_fields(&text);
    Ok(intern_js_str(vm, &name))
}

pub(super) fn js_container_query_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let (_, query) = container_fields(&text);
    Ok(intern_js_str(vm, &query))
}

pub(super) fn js_grouping_rules_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_type = get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    let _ = sync_rule_children(vm, host, obj, this, rule_type == 7)?;
    Ok(get_hidden_value(vm, host, obj, "__ks_rules_list"))
}

pub(super) fn js_grouping_insert_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_text = normalize_css_text(&arg_str(vm, args, 0));
    let text = hidden_text(vm, host, obj, "__ks_text");
    let mut inner = split_top_level_rules(rule_body(&text));
    let len = inner.len() as i32;
    let requested = arg_i32(vm, args, 1, 0);
    let index = if args.len() > 1 && !args[1].is_undefined() {
        requested
    } else {
        0
    };
    if index < 0 || index > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index is greater than the number of rules.",
        ));
    }
    if let Some(keyword) = at_keyword(&rule_text)
        && (keyword == "import" || keyword == "namespace")
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Rule cannot be inserted here.",
        ));
    }
    if !is_valid_css_rule(&rule_text) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to parse rule.",
        ));
    }
    inner.insert(index as usize, rule_text);
    let prelude = rule_prelude(&text).to_owned();
    let new_text = format!("{prelude} {{ {} }}", inner.join(" "));
    let text_val = intern_js_str(vm, &new_text);
    install_hidden(vm, host, obj, "__ks_text", text_val);
    let _ = sync_rule_children(vm, host, obj, this, false)?;
    Ok(Value::from_i32(index))
}

pub(super) fn js_grouping_delete_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let mut inner = split_top_level_rules(rule_body(&text));
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 || index >= inner.len() as i32 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index is greater than or equal to the number of rules.",
        ));
    }
    inner.remove(index as usize);
    let prelude = rule_prelude(&text).to_owned();
    let new_text = format!("{prelude} {{ {} }}", inner.join(" "));
    let text_val = intern_js_str(vm, &new_text);
    install_hidden(vm, host, obj, "__ks_text", text_val);
    let _ = sync_rule_children(vm, host, obj, this, false)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_keyframes_name_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let mut name = hidden_text(vm, host, obj, "__ks_name");
    if name.is_empty() {
        let text = hidden_text(vm, host, obj, "__ks_text");
        name = keyframes_name(&text);
    }
    Ok(intern_js_str(vm, &name))
}

pub(super) fn js_keyframes_name_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let name = arg_str(vm, args, 0).trim().to_owned();
    let name_val = intern_js_str(vm, &name);
    install_hidden(vm, host, obj, "__ks_name", name_val);
    Ok(Value::UNDEFINED)
}

pub(super) fn js_keyframes_append_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_text = normalize_css_text(&arg_str(vm, args, 0));
    if rule_text.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let text = hidden_text(vm, host, obj, "__ks_text");
    let mut inner = split_top_level_rules(rule_body(&text));
    inner.push(rule_text);
    let name = hidden_text(vm, host, obj, "__ks_name");
    let new_text = format!(
        "@keyframes {} {{ {} }}",
        serialize_keyframes_name(&name),
        inner.join(" ")
    );
    let text_val = intern_js_str(vm, &new_text);
    install_hidden(vm, host, obj, "__ks_text", text_val);
    let _ = sync_rule_children(vm, host, obj, this, true)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_keyframes_find_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let query = arg_str(vm, args, 0).trim().to_owned();
    let text = hidden_text(vm, host, obj, "__ks_text");
    let inner = split_top_level_rules(rule_body(&text));
    let values = sync_rule_children(vm, host, obj, this, true)?;
    for (index, rule_text) in inner.iter().enumerate().rev() {
        if rule_prelude(rule_text).trim() == query.as_str()
            && let Some(value) = values.get(index)
        {
            return Ok(*value);
        }
    }
    Ok(Value::NULL)
}

pub(super) fn js_keyframes_delete_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let query = arg_str(vm, args, 0).trim().to_owned();
    let text = hidden_text(vm, host, obj, "__ks_text");
    let mut inner = split_top_level_rules(rule_body(&text));
    let before = inner.len();
    inner.retain(|rule_text| rule_prelude(rule_text).trim() != query.as_str());
    if inner.len() != before {
        let name = hidden_text(vm, host, obj, "__ks_name");
        let new_text = format!(
            "@keyframes {} {{ {} }}",
            serialize_keyframes_name(&name),
            inner.join(" ")
        );
        let text_val = intern_js_str(vm, &new_text);
        install_hidden(vm, host, obj, "__ks_text", text_val);
        let _ = sync_rule_children(vm, host, obj, this, true)?;
    }
    Ok(Value::UNDEFINED)
}
