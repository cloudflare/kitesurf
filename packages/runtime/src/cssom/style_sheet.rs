// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSStyleSheet native methods and prototype installer.

use markup5ever::LocalName;
use url::Url;
use wind::HostHandle;
use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{HostObjData, WaveWindState, type_error, with_state, with_state_mut};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement};
use crate::wind_interface;

use super::helpers::{
    arg_i32, arg_str, get_hidden_value, get_prop_named, global_object_value, host_handle_of,
    is_truthy, make_dom_exception, registry_get, registry_set, rejected_promise, resolved_promise,
    throw_dom_exception,
};
use super::host_traps::create_style_sheet;
use super::rule_text::{at_keyword, is_valid_css_rule, normalize_css_text, split_top_level_rules};
use super::rules::{
    normalized_sheet_rules, refresh_style_element_text, sheet_is_constructed,
    sheet_mark_constructed, sheet_media_text, sheet_meta_base_url_key, sheet_meta_doc_key,
    sheet_meta_media_key, sheet_meta_media_list_key, sheet_owner, sheet_rule_list,
    sync_adopted_style_sheets, sync_sheet_rule_list, write_sheet_rules,
};
use super::stylesheet::{create_media_list, media_entries, media_text_join};

fn sheet_handle(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<HostHandle, JsError> {
    let h = match host_handle_of(vm, this) {
        Some(h) => h,
        None => {
            let obj = this
                .as_object()
                .ok_or_else(|| type_error("Illegal invocation"))?;
            let raw = get_hidden_value(vm, host, obj, "__ks_sheet_h")
                .as_i32()
                .unwrap_or(-1);
            if raw < 0 {
                return Err(type_error("Illegal invocation"));
            }
            HostHandle::new(raw as u32)
        }
    };
    let ok = with_state(|s| matches!(s.host_objs.get(h), Some(HostObjData::StyleSheet { .. })));
    if ok {
        Ok(h)
    } else {
        Err(type_error("Illegal invocation"))
    }
}

pub(super) fn js_rule_list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(Value::NULL);
    }
    let key = index.to_string();
    match get_prop_named(vm, host, Value::from_object(obj), &key) {
        Ok(value) if !value.is_undefined() => Ok(value),
        _ => Ok(Value::NULL),
    }
}

fn set_sheet_css(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    this: Value,
    css: &str,
) -> Result<(), JsError> {
    let rules: Vec<String> = split_top_level_rules(css)
        .into_iter()
        .filter(|rule| at_keyword(rule).as_deref() != Some("import"))
        .collect();
    let owner = with_state(|s| sheet_owner(s, h));
    with_state_mut(|s| {
        write_sheet_rules(s, h, rules.clone());
        refresh_style_element_text(s, owner, &rules);
    });
    let _ = sync_sheet_rule_list(vm, host, h, this)?;
    Ok(())
}

pub(super) fn js_style_sheet_replace_sync(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    if !sheet_is_constructed(vm, host, h) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotAllowedError",
            "replaceSync is not allowed on non-constructed style sheets.",
        ));
    }
    let css = arg_str(vm, args, 0);
    set_sheet_css(vm, host, h, this, &css)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_style_sheet_replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    if !sheet_is_constructed(vm, host, h) {
        let reason = make_dom_exception(
            vm,
            host,
            "NotAllowedError",
            "replace is not allowed on non-constructed style sheets.",
        );
        return rejected_promise(vm, host, reason);
    }
    let css = arg_str(vm, args, 0);
    set_sheet_css(vm, host, h, this, &css)?;
    resolved_promise(vm, host, this)
}
fn js_css_style_sheet_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut disabled = false;
    let mut base_url: Option<String> = None;
    let mut media_text = String::new();
    if let Some(options) = args.first().copied()
        && options.is_object()
    {
        let disabled_value =
            get_prop_named(vm, host, options, "disabled").unwrap_or(Value::UNDEFINED);
        if !disabled_value.is_undefined() {
            disabled = is_truthy(disabled_value);
        }
        let base_url_value =
            get_prop_named(vm, host, options, "baseURL").unwrap_or(Value::UNDEFINED);
        if !base_url_value.is_undefined() && !base_url_value.is_null() {
            let raw = with_js_str(vm, base_url_value, |s| s.to_owned());
            let resolved = {
                let doc_url = with_state(|s| s.url.clone());
                Url::parse(&raw).ok().or_else(|| doc_url.join(&raw).ok())
            };
            match resolved {
                Some(url) => base_url = Some(url.to_string()),
                None => {
                    return Err(throw_dom_exception(
                        vm,
                        host,
                        "NotAllowedError",
                        "Invalid base URL",
                    ));
                }
            }
        }
        let media_value = get_prop_named(vm, host, options, "media").unwrap_or(Value::UNDEFINED);
        if !media_value.is_undefined() && !media_value.is_null() {
            let raw = if media_value.is_object() {
                get_prop_named(vm, host, media_value, "mediaText")
                    .map(|value| with_js_str(vm, value, |s| s.to_owned()))
                    .unwrap_or_default()
            } else {
                with_js_str(vm, media_value, |s| s.to_owned())
            };
            media_text = media_text_join(&media_entries(&raw));
        }
    }
    let base_url = base_url.or_else(|| Some(with_state(|s| s.page.doc.base_url().to_string())));
    let value = create_style_sheet(vm, None, None);
    if let Some(id) = value.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            let h = header.host_handle();
            with_state_mut(|s| {
                if let Some(HostObjData::StyleSheet { disabled: slot, .. }) = s.host_objs.get_mut(h)
                {
                    *slot = disabled;
                }
            });
            sheet_mark_constructed(vm, host, h);
            if let Some(url) = base_url {
                let url_value = intern_js_str(vm, &url);
                registry_set(vm, host, &sheet_meta_base_url_key(h), url_value);
            }
            let media_value = intern_js_str(vm, &media_text);
            registry_set(vm, host, &sheet_meta_media_key(h), media_value);
            let doc_node = {
                let global = global_object_value(vm);
                global
                    .and_then(|global| get_prop_named(vm, host, global, "document").ok())
                    .and_then(|doc| WaveWindState::unwrap_node(vm, doc))
                    .or_else(|| with_state(|s| Some(s.page.document_root())))
            };
            if let Some(doc_node) = doc_node {
                registry_set(
                    vm,
                    host,
                    &sheet_meta_doc_key(h),
                    Value::from_i32(doc_node.raw() as i32),
                );
            }
        }
    }
    Ok(value)
}

fn js_style_sheet_rules_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let readable = with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::StyleSheet { readable, .. }) => *readable,
        _ => true,
    });
    if !readable {
        return Err(throw_dom_exception(
            vm,
            host,
            "SecurityError",
            "Failed to read the 'cssRules' property from 'CSSStyleSheet': Cannot access rules",
        ));
    }
    sync_sheet_rule_list(vm, host, h, this)
}

fn js_style_sheet_disabled_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let owner = with_state(|s| sheet_owner(s, h));
    if let Some(node) = owner
        && let Some(disabled) = with_state_mut(|s| s.page.doc.stylesheet_disabled(node))
    {
        return Ok(if disabled { Value::TRUE } else { Value::FALSE });
    }
    let disabled = with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::StyleSheet { disabled, .. }) => *disabled,
        _ => false,
    });
    Ok(if disabled { Value::TRUE } else { Value::FALSE })
}

fn js_style_sheet_disabled_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let disabled = is_truthy(args.first().copied().unwrap_or(Value::UNDEFINED));
    let owner = with_state(|s| sheet_owner(s, h));
    with_state_mut(|s| {
        if let Some(HostObjData::StyleSheet { disabled: slot, .. }) = s.host_objs.get_mut(h) {
            *slot = disabled;
        }
        if let Some(node) = owner {
            s.page.doc.set_stylesheet_disabled(node, disabled);
            s.page.mark_mutated();
        }
    });
    sync_adopted_style_sheets(vm, host);
    Ok(Value::UNDEFINED)
}

fn js_style_sheet_href_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let href = with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::StyleSheet { href, .. }) => href.clone(),
        _ => None,
    });
    Ok(match href {
        Some(href) => intern_js_str(vm, &href),
        None => Value::NULL,
    })
}

fn js_style_sheet_owner_node_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let owner = with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::StyleSheet { owner, .. }) => *owner,
        _ => None,
    });
    Ok(match owner {
        Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
        None => Value::NULL,
    })
}

fn js_style_sheet_owner_rule_get(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

fn js_style_sheet_type_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(intern_js_str(vm, "text/css"))
}

fn js_style_sheet_parent_style_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let key = format!("sheet_parent_{}", h.raw());
    Ok(match registry_get(vm, host, &key) {
        Some(value) if value.is_object() => value,
        _ => Value::NULL,
    })
}

fn js_style_sheet_title_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let owner = with_state(|s| sheet_owner(s, h));
    let Some(node) = owner else {
        return Ok(Value::NULL);
    };
    let title = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from("title"))
            .map(|(_, value)| value.to_owned())
    });
    Ok(match title {
        Some(title) if !title.is_empty() => intern_js_str(vm, &title),
        _ => Value::NULL,
    })
}

fn js_style_sheet_media_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let key = sheet_meta_media_list_key(h);
    if let Some(value) = registry_get(vm, host, &key)
        && value.is_object()
    {
        return Ok(value);
    }
    let media_key = sheet_meta_media_key(h);
    let text = if registry_get(vm, host, &media_key).is_some() {
        sheet_media_text(vm, host, h)
    } else {
        let owner = with_state(|s| sheet_owner(s, h));
        match owner {
            Some(node) => with_state(|s| {
                s.page
                    .get_attribute(node, &LocalName::from("media"))
                    .map(|(_, value)| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "all".to_owned())
            }),
            None => String::new(),
        }
    };
    let list = create_media_list(vm, host, &text, Some(h), Value::NULL);
    registry_set(vm, host, &key, list);
    Ok(list)
}

fn shift_sheet_rule_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    insert_at: Option<usize>,
    delete_at: Option<usize>,
) -> Result<(), JsError> {
    let list = sheet_rule_list(vm, host, h);
    let Some(list_obj) = list.as_object() else {
        return Ok(());
    };
    let old_len = get_hidden_value(vm, host, list_obj, "__ks_idx_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    let mut values = Vec::with_capacity(old_len);
    for index in 0..old_len {
        values.push(get_prop_named(vm, host, list, &index.to_string()).unwrap_or(Value::UNDEFINED));
    }
    if let Some(index) = insert_at
        && index <= values.len()
    {
        values.insert(index, Value::UNDEFINED);
    }
    if let Some(index) = delete_at
        && index < values.len()
    {
        values.remove(index);
    }
    for (index, value) in values.iter().enumerate() {
        let key = intern_js_str(vm, &index.to_string());
        let desc = PropDesc::data(*value, false, true, true);
        let _ = wind::vm::define_own_property(vm, host, list, key, &desc)?;
    }
    Ok(())
}

fn insert_sheet_rule_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    this: Value,
    rule: String,
    index: i32,
) -> Result<i32, JsError> {
    let mut rules = with_state(|s| normalized_sheet_rules(s, h));
    let len = rules.len() as i32;
    if index < 0 || index > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index is greater than the number of rules.",
        ));
    }
    if sheet_is_constructed(vm, host, h)
        && let Some(keyword) = at_keyword(&rule)
        && keyword == "import"
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Import rules are not allowed in constructed stylesheets.",
        ));
    }
    if !is_valid_css_rule(&rule) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to parse rule.",
        ));
    }
    rules.insert(index as usize, rule);
    let owner = with_state(|s| sheet_owner(s, h));
    with_state_mut(|s| {
        write_sheet_rules(s, h, rules.clone());
        refresh_style_element_text(s, owner, &rules);
    });
    shift_sheet_rule_list(vm, host, h, Some(index as usize), None)?;
    let _ = sync_sheet_rule_list(vm, host, h, this)?;
    Ok(index)
}

fn delete_sheet_rule_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    this: Value,
    index: i32,
) -> Result<(), JsError> {
    let mut rules = with_state(|s| normalized_sheet_rules(s, h));
    if index < 0 || index >= rules.len() as i32 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index is greater than or equal to the number of rules.",
        ));
    }
    rules.remove(index as usize);
    let owner = with_state(|s| sheet_owner(s, h));
    with_state_mut(|s| {
        write_sheet_rules(s, h, rules.clone());
        refresh_style_element_text(s, owner, &rules);
    });
    shift_sheet_rule_list(vm, host, h, None, Some(index as usize))?;
    let _ = sync_sheet_rule_list(vm, host, h, this)?;
    Ok(())
}

fn js_style_sheet_insert_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    if args.first().is_none_or(|value| value.is_undefined()) {
        return Err(type_error("insertRule requires at least 1 argument"));
    }
    let rule = normalize_css_text(&arg_str(vm, args, 0));
    let index = if args.len() > 1 && !args[1].is_undefined() {
        arg_i32(vm, args, 1, 0)
    } else {
        0
    };
    let index = insert_sheet_rule_at(vm, host, h, this, rule, index)?;
    Ok(Value::from_i32(index))
}

fn js_style_sheet_delete_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    if args.first().is_none_or(|value| value.is_undefined()) {
        return Err(type_error("deleteRule requires at least 1 argument"));
    }
    let index = arg_i32(vm, args, 0, 0);
    delete_sheet_rule_at(vm, host, h, this, index)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_style_sheet_add_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let selector = match args.first().copied() {
        Some(value) if !value.is_undefined() => with_js_str(vm, value, |s| s.to_owned()),
        _ => "undefined".to_owned(),
    };
    let mut style = match args.get(1).copied() {
        Some(value) if !value.is_undefined() => with_js_str(vm, value, |s| s.to_owned()),
        _ => String::new(),
    };
    let trimmed = style.trim_end();
    if !trimmed.is_empty() && !trimmed.ends_with(';') && !trimmed.ends_with('}') {
        style.push(';');
    }
    let rule = normalize_css_text(&format!("{selector} {{ {style} }}"));
    let index = if args.len() > 2 && !args[2].is_undefined() {
        arg_i32(vm, args, 2, 0)
    } else {
        with_state(|s| normalized_sheet_rules(s, h).len() as i32)
    };
    let _ = insert_sheet_rule_at(vm, host, h, this, rule, index)?;
    Ok(Value::from_i32(-1))
}

pub(super) fn js_style_sheet_remove_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, host, this)?;
    let index = if args.first().is_some_and(|value| !value.is_undefined()) {
        arg_i32(vm, args, 0, 0)
    } else {
        0
    };
    delete_sheet_rule_at(vm, host, h, this, index)?;
    Ok(Value::UNDEFINED)
}

wind_interface! {
    pub(super) fn install_style_sheet_proto(vm, host, proto) {
        readonly "cssRules" => js_style_sheet_rules_get;
        readonly "rules" => js_style_sheet_rules_get;
        prop "disabled" => (js_style_sheet_disabled_get, js_style_sheet_disabled_set);
        readonly "href" => js_style_sheet_href_get;
        readonly "ownerNode" => js_style_sheet_owner_node_get;
        readonly "ownerRule" => js_style_sheet_owner_rule_get;
        readonly "parentStyleSheet" => js_style_sheet_parent_style_sheet_get;
        readonly "title" => js_style_sheet_title_get;
        readonly "media" => js_style_sheet_media_get;
        readonly "type" => js_style_sheet_type_get;
        method "insertRule" => js_style_sheet_insert_rule;
        method "deleteRule" => js_style_sheet_delete_rule;
        ctor "CSSStyleSheet" => js_css_style_sheet_ctor;
    }
}
