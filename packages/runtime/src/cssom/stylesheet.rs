// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! MediaList, CSSImportRule.styleSheet and document/shadow style sheet collections.

use markup5ever::LocalName;
use wave_dom::NodeId;
use wind::HostHandle;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{HostObjData, WaveWindState, type_error, with_state, with_state_mut};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::helpers::{
    alloc_host_obj, alloc_ordinary, arg_i32, arg_str, get_hidden_value, global_ctor_proto,
    hidden_text, host_handle_of, install_hidden, is_truthy, registry_get, registry_set,
    throw_dom_exception,
};
use super::extensions::create_style_sheet_list;
use super::rule_methods::update_sheet_rule_text;
use super::rule_text::{
    after_at_keyword, at_keyword, at_rule_prelude, normalize_css_text, parse_css_url, rule_body,
    split_top_level_rules,
};
use super::rules::{
    adopted_array_for_scope, node_sheet_key, read_js_array_values, register_adopted_scope,
    replace_js_array_contents, scope_is_shadow, scope_key_for_node, sheet_constructor_doc,
    sheet_is_constructed, sheet_meta_media_key, sync_adopted_style_sheets,
};

pub(super) fn media_entries(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                let part = text[start..index].trim();
                if !part.is_empty() {
                    out.push(part.to_owned());
                }
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    let part = text[start..].trim();
    if !part.is_empty() {
        out.push(part.to_owned());
    }
    out
}

pub(super) fn media_text_join(entries: &[String]) -> String {
    entries.join(", ")
}

fn sync_media_list_indices(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    entries: &[String],
) {
    let prev = get_hidden_value(vm, host, obj, "__ks_media_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    for (index, entry) in entries.iter().enumerate() {
        let key = intern_js_str(vm, &index.to_string());
        let value = intern_js_str(vm, entry);
        let desc = PropDesc::data(value, true, true, true);
        let _ = wind::vm::define_own_property(vm, host, Value::from_object(obj), key, &desc);
    }
    for index in entries.len()..prev {
        let atom = vm.intern(&index.to_string());
        let _ = wind::vm::delete_property(vm, host, Value::from_object(obj), atom);
    }
    install_hidden(
        vm,
        host,
        obj,
        "__ks_media_len",
        Value::from_i32(entries.len() as i32),
    );
}

pub(super) fn create_media_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    text: &str,
    sheet_h: Option<HostHandle>,
    rule: Value,
) -> Value {
    let proto = global_ctor_proto(vm, host, "MediaList").or(vm.intrinsics.object_proto);
    let obj = alloc_ordinary(vm, proto);
    let entries = media_entries(text);
    let normalized = media_text_join(&entries);
    let text_val = intern_js_str(vm, &normalized);
    install_hidden(vm, host, obj, "__ks_media", text_val);
    install_hidden(
        vm,
        host,
        obj,
        "__ks_media_sheet_h",
        Value::from_i32(sheet_h.map(|h| h.raw() as i32).unwrap_or(-1)),
    );
    install_hidden(vm, host, obj, "__ks_media_rule", rule);
    sync_media_list_indices(vm, host, obj, &entries);
    Value::from_object(obj)
}

fn media_list_target(_vm: &Vm, this: Value) -> Result<ObjectId, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(obj)
}

fn media_list_entries_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> Vec<String> {
    let text = hidden_text(vm, host, obj, "__ks_media");
    media_entries(&text)
}

fn set_media_list_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    text: &str,
) -> Result<(), JsError> {
    let entries = media_entries(text);
    let normalized = media_text_join(&entries);
    let text_val = intern_js_str(vm, &normalized);
    install_hidden(vm, host, obj, "__ks_media", text_val);
    sync_media_list_indices(vm, host, obj, &entries);
    let sheet_raw = get_hidden_value(vm, host, obj, "__ks_media_sheet_h")
        .as_i32()
        .unwrap_or(-1);
    if sheet_raw >= 0 {
        let value = intern_js_str(vm, &normalized);
        registry_set(
            vm,
            host,
            &sheet_meta_media_key(HostHandle::new(sheet_raw as u32)),
            value,
        );
    }
    let rule = get_hidden_value(vm, host, obj, "__ks_media_rule");
    if let Some(rule_obj) = rule.as_object() {
        let old_text = hidden_text(vm, host, rule_obj, "__ks_text");
        if at_keyword(&old_text).as_deref() == Some("media") {
            let body = rule_body(&old_text).to_owned();
            let new_text = if normalized.is_empty() {
                format!("@media all {{ {body} }}")
            } else {
                format!("@media {normalized} {{ {body} }}")
            };
            let _ = update_sheet_rule_text(vm, host, rule_obj, &normalize_css_text(&new_text));
        }
    }
    Ok(())
}

pub(super) fn js_media_list_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let len = media_list_entries_of(vm, host, obj).len();
    Ok(Value::from_i32(len as i32))
}

pub(super) fn js_media_list_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let text = hidden_text(vm, host, obj, "__ks_media");
    Ok(intern_js_str(vm, &text))
}

pub(super) fn js_media_list_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let text = if value.is_nullish() {
        String::new()
    } else {
        with_js_str(vm, value, |s| s.to_owned())
    };
    set_media_list_text(vm, host, obj, &text)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_media_list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(Value::NULL);
    }
    let entries = media_list_entries_of(vm, host, obj);
    Ok(match entries.get(index as usize) {
        Some(entry) => intern_js_str(vm, entry),
        None => Value::NULL,
    })
}

pub(super) fn js_media_list_append_medium(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let medium = arg_str(vm, args, 0).trim().to_owned();
    if medium.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let mut entries = media_list_entries_of(vm, host, obj);
    if !entries.contains(&medium) {
        entries.push(medium);
        let text = media_text_join(&entries);
        set_media_list_text(vm, host, obj, &text)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn js_media_list_delete_medium(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let medium = arg_str(vm, args, 0).trim().to_owned();
    let mut entries = media_list_entries_of(vm, host, obj);
    let Some(position) = entries.iter().position(|entry| *entry == medium) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The medium is not in the media list.",
        ));
    };
    entries.remove(position);
    let text = media_text_join(&entries);
    set_media_list_text(vm, host, obj, &text)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_media_list_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    js_media_list_text_get(vm, host, this, args)
}

fn media_rule_media_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    let existing = get_hidden_value(vm, host, obj, "__ks_media_list");
    if existing.is_object() {
        return Ok(existing);
    }
    let text = hidden_text(vm, host, obj, "__ks_text");
    let media_text = if at_keyword(&text).as_deref() == Some("media") {
        at_rule_prelude(&text)
    } else {
        String::new()
    };
    let list = create_media_list(vm, host, &media_text, None, Value::from_object(obj));
    install_hidden(vm, host, obj, "__ks_media_list", list);
    Ok(list)
}

pub(super) fn js_media_rule_media_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    media_rule_media_list(vm, host, obj)
}

pub(super) fn js_media_rule_media_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let list = media_rule_media_list(vm, host, obj)?;
    let Some(list_obj) = list.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let text = if value.is_nullish() {
        String::new()
    } else {
        with_js_str(vm, value, |s| s.to_owned())
    };
    set_media_list_text(vm, host, list_obj, &text)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn js_import_rule_style_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let existing = get_hidden_value(vm, host, obj, "__ks_import_sheet");
    if existing.is_object() {
        return Ok(existing);
    }
    let text = hidden_text(vm, host, obj, "__ks_text");
    let rest = after_at_keyword(&text);
    let lower = rest.to_ascii_lowercase();
    let raw_url = if let Some(index) = lower.find("url(") {
        parse_css_url(&rest[index..])
    } else {
        rest.split_whitespace()
            .next()
            .map(|token| token.trim_matches('"').trim_matches('\'').to_owned())
    };
    let href = raw_url.map(|raw| {
        with_state(|s| s.resolve_url(&raw))
            .map(|url| url.to_string())
            .unwrap_or(raw)
    });
    let proto = with_state(|s| s.protos.css_style_sheet);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::StyleSheet {
            owner: None,
            href,
            disabled: false,
            rules: Vec::new(),
        })
    });
    let sheet = Value::from_object(alloc_host_obj(vm, h, proto));
    let parent_sheet = get_hidden_value(vm, host, obj, "__ks_parent_sheet");
    registry_set(vm, host, &format!("sheet_parent_{}", h.raw()), parent_sheet);
    install_hidden(vm, host, obj, "__ks_import_sheet", sheet);
    Ok(sheet)
}

fn sheet_handle_from_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<HostHandle> {
    if let Some(h) = host_handle_of(vm, value) {
        return Some(h);
    }
    let obj = value.as_object()?;
    let raw = get_hidden_value(vm, host, obj, "__ks_sheet_h").as_i32()?;
    (raw >= 0).then(|| HostHandle::new(raw as u32))
}

fn refresh_sheet_from_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    node: NodeId,
    is_style: bool,
) {
    let Some(h) = sheet_handle_from_value(vm, host, value) else {
        return;
    };
    let rules = is_style.then(|| {
        let css = with_state(|s| s.page.text_content(node));
        split_top_level_rules(&css)
    });
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node));
    with_state_mut(|s| {
        if let Some(HostObjData::StyleSheet {
            disabled: slot,
            rules: slot_rules,
            ..
        }) = s.host_objs.get_mut(h)
        {
            if let Some(rules) = rules {
                *slot_rules = rules;
            }
            if let Some(disabled) = disabled {
                *slot = disabled;
            }
        }
    });
}

fn sheet_for_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    is_style: bool,
) -> Value {
    let key = node_sheet_key(node);
    if let Some(value) = registry_get(vm, host, &key)
        && value.is_object()
    {
        refresh_sheet_from_node(vm, host, value, node, is_style);
        return value;
    }
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
    let (href, css) = if is_style {
        let css = with_state(|s| s.page.text_content(node));
        (None, css)
    } else {
        let href_raw = with_state(|s| {
            s.page
                .get_attribute(node, &LocalName::from("href"))
                .map(|(_, value)| value.to_owned())
        });
        let resolved = href_raw.as_deref().map(|raw| {
            with_state(|s| s.resolve_url(raw))
                .map(|url| url.to_string())
                .unwrap_or_else(|| raw.to_owned())
        });
        let css = if let Some(ref url) = resolved {
            match with_state_mut(|s| s.fetch_resource("GET", url)) {
                Some(resp) if resp.status < 400 => String::from_utf8_lossy(&resp.body).into_owned(),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        (resolved, css)
    };
    let rules = split_top_level_rules(&css);
    let proto = with_state(|s| s.protos.css_style_sheet);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::StyleSheet {
            owner: Some(node),
            href,
            disabled,
            rules,
        })
    });
    let obj = alloc_ordinary(vm, proto);
    install_hidden(
        vm,
        host,
        obj,
        "__ks_sheet_h",
        Value::from_i32(h.raw() as i32),
    );
    let value = Value::from_object(obj);
    registry_set(vm, host, &key, value);
    value
}

fn link_is_disabled(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    with_state(|s| s.page.has_attribute(node, &LocalName::from("disabled")))
}

fn collect_style_sheet_items(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    scope: NodeId,
) -> Vec<Value> {
    let elements = with_state(|s| s.page.get_elements_by_tag_name(scope, "*"));
    let mut items = Vec::new();
    for node in elements {
        let tag = with_state(|s| {
            s.page
                .local_name(node)
                .map(|name| name.to_string())
                .unwrap_or_default()
        });
        if tag == "style" {
            if registry_get(vm, host, &format!("adopted_style_node_{}", node.raw()))
                .is_some_and(is_truthy)
            {
                continue;
            }
            items.push(sheet_for_node(vm, host, node, true));
        } else if tag == "link" {
            let rel = with_state(|s| {
                s.page
                    .get_attribute(node, &LocalName::from("rel"))
                    .map(|(_, value)| value.to_owned())
                    .unwrap_or_default()
            });
            if !rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("stylesheet"))
            {
                continue;
            }
            if link_is_disabled(vm, host, node) {
                continue;
            }
            items.push(sheet_for_node(vm, host, node, false));
        }
    }
    items
}

pub(super) fn js_document_style_sheets(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = WaveWindState::unwrap_node(vm, this)
        .unwrap_or_else(|| with_state(|s| s.page.document_root()));
    let items = collect_style_sheet_items(vm, host, root);
    Ok(create_style_sheet_list(vm, host, &items))
}

pub(super) fn js_shadow_style_sheets(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(root) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(create_style_sheet_list(vm, host, &[]));
    };
    let items = collect_style_sheet_items(vm, host, root);
    Ok(create_style_sheet_list(vm, host, &items))
}

pub(super) fn js_html_style_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(sheet_for_node(vm, host, node, true))
}

pub(super) fn js_html_link_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(sheet_for_node(vm, host, node, false))
}

pub(super) fn js_shadow_inner_html_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let html = with_state(|s| s.page.inner_html(node));
    Ok(intern_js_str(vm, &html))
}

pub(super) fn js_shadow_inner_html_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let html = arg_str(vm, args, 0);
    let ok = with_state_mut(|s| s.page.set_inner_html(node, &html));
    if ok {
        let styles = with_state(|s| s.page.get_elements_by_tag_name(node, "style"));
        with_state_mut(|s| {
            for style in styles {
                let css = s.page.text_content(style);
                if crate::script_gate::style_element_allowed_on(&s.page, style, &css) {
                    s.page.doc.update_style_element(style);
                }
            }
            s.page.mark_mutated();
        });
    }
    Ok(Value::UNDEFINED)
}

fn scope_owner_document_node(vm: &Vm, node: NodeId) -> Option<NodeId> {
    if scope_is_shadow(vm, node) {
        with_state(|s| Some(s.page.document_root()))
    } else {
        Some(node)
    }
}

pub(super) fn js_adopted_style_sheets_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    register_adopted_scope(vm, host, node);
    let key = scope_key_for_node(vm, node);
    Ok(adopted_array_for_scope(vm, host, &key))
}

pub(super) fn js_adopted_style_sheets_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    register_adopted_scope(vm, host, node);
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !value.is_object() {
        return Err(type_error("adoptedStyleSheets requires a sequence"));
    }
    let items = read_js_array_values(vm, host, value);
    let target_doc = scope_owner_document_node(vm, node);
    for item in &items {
        let Some(h) = sheet_handle_from_value(vm, host, *item) else {
            return Err(type_error(
                "adoptedStyleSheets requires CSSStyleSheet objects",
            ));
        };
        let is_sheet =
            with_state(|s| matches!(s.host_objs.get(h), Some(HostObjData::StyleSheet { .. })));
        if !is_sheet {
            return Err(type_error(
                "adoptedStyleSheets requires CSSStyleSheet objects",
            ));
        }
        if !sheet_is_constructed(vm, host, h) {
            return Err(throw_dom_exception(
                vm,
                host,
                "NotAllowedError",
                "Style sheets must be constructed to be adopted.",
            ));
        }
        if let (Some(sheet_doc), Some(target_doc)) =
            (sheet_constructor_doc(vm, host, h), target_doc)
            && sheet_doc != target_doc
        {
            return Err(throw_dom_exception(
                vm,
                host,
                "NotAllowedError",
                "Style sheet was constructed in a different document.",
            ));
        }
    }
    let key = scope_key_for_node(vm, node);
    let array = adopted_array_for_scope(vm, host, &key);
    replace_js_array_contents(vm, host, array, &items)?;
    sync_adopted_style_sheets(vm, host);
    Ok(Value::UNDEFINED)
}
