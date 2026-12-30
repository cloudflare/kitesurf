// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS rule and rule-list object construction, sheet rule state and adopted-sheet syncing.

use markup5ever::LocalName;
use url::Url;
use wave_dom::NodeId;
use wind::HostHandle;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{HostObjData, WaveWindState, make_js_array, with_state, with_state_mut};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::helpers::{
    alloc_ordinary, get_hidden_value, get_prop_named, global_ctor_proto, hidden_text,
    host_handle_of, install_hidden, is_truthy, registry_get, registry_set,
};
use super::host_traps::get_or_create_style_decl;
use super::inline_style::{declarations_parse_empty, inline_get_css_text, inline_set_css_text};
use super::rule_methods::update_sheet_rule_text;
use super::rule_text::{
    at_keyword, at_rule_prelude, classify_rule, keyframes_name, normalize_css_text,
    parse_namespace_rule, proto_name_for_type, rule_body, rule_prelude, split_top_level_rules,
};

const PAGE_RULE_TYPE: i32 = 6;
const MARGIN_RULE_TYPE: i32 = 9;
const MARGIN_RULE_NAMES: [&str; 16] = [
    "top-left-corner",
    "top-left",
    "top-center",
    "top-right",
    "top-right-corner",
    "bottom-left-corner",
    "bottom-left",
    "bottom-center",
    "bottom-right",
    "bottom-right-corner",
    "left-top",
    "left-middle",
    "left-bottom",
    "right-top",
    "right-middle",
    "right-bottom",
];

pub(super) fn is_margin_rule_name(name: &str) -> bool {
    MARGIN_RULE_NAMES.contains(&name)
}

#[derive(Clone, Copy)]
struct RuleContext {
    parent_sheet: Value,
    parent_rule: Value,
    sheet_h: Option<u32>,
}

fn parent_rule_type(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, parent: Value) -> i32 {
    let Some(obj) = parent.as_object() else {
        return 0;
    };
    get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0)
}

fn classify_with_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    text: &str,
    in_keyframes: bool,
    parent: Value,
) -> (i32, &'static str) {
    let rule_type = classify_rule(text, in_keyframes);
    let Some(keyword) = at_keyword(text) else {
        return (rule_type, proto_name_for_type(rule_type));
    };
    if rule_type == 0 && keyword.as_str() == "page" {
        return (PAGE_RULE_TYPE, "CSSPageRule");
    }
    if rule_type == 0 && keyword.as_str() == "layer" {
        let proto = if text.contains('{') {
            "CSSLayerBlockRule"
        } else {
            "CSSLayerStatementRule"
        };
        return (0, proto);
    }
    if rule_type == 0
        && is_margin_rule_name(&keyword)
        && parent_rule_type(vm, host, parent) == PAGE_RULE_TYPE
    {
        return (MARGIN_RULE_TYPE, "CSSMarginRule");
    }
    (rule_type, proto_name_for_type(rule_type))
}

fn page_has_only_bad_children(text: &str) -> bool {
    let segments = split_top_level_rules(rule_body(text));
    if segments.is_empty() {
        return false;
    }
    for segment in &segments {
        let Some(keyword) = at_keyword(segment) else {
            return false;
        };
        if is_margin_rule_name(&keyword) {
            return false;
        }
    }
    true
}

fn sanitize_rule_text(text: &str, rule_type: i32) -> String {
    if rule_type == 1 {
        let body = rule_body(text);
        if !body.trim().is_empty()
            && !body.contains('{')
            && with_state(|s| declarations_parse_empty(&s.page.doc, body))
        {
            return format!("{} {{}}", rule_prelude(text));
        }
    }
    if rule_type == PAGE_RULE_TYPE && page_has_only_bad_children(text) {
        let selector = at_rule_prelude(text);
        if selector.is_empty() {
            return "@page { }".to_owned();
        }
        return format!("@page {selector} {{ }}");
    }
    text.to_owned()
}

fn create_rule_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    raw_text: &str,
    ctx: RuleContext,
    sheet_index: Option<u32>,
    in_keyframes: bool,
) -> Value {
    let normalized = normalize_css_text(raw_text);
    let (rule_type, proto_name) =
        classify_with_context(vm, host, &normalized, in_keyframes, ctx.parent_rule);
    let text = sanitize_rule_text(&normalized, rule_type);
    let proto = global_ctor_proto(vm, host, proto_name).or(vm.intrinsics.object_proto);
    let obj = alloc_ordinary(vm, proto);
    let text_val = intern_js_str(vm, &text);
    install_hidden(vm, host, obj, "__ks_text", text_val);
    install_hidden(vm, host, obj, "__ks_type", Value::from_i32(rule_type));
    install_hidden(vm, host, obj, "__ks_parent_sheet", ctx.parent_sheet);
    install_hidden(vm, host, obj, "__ks_parent_rule", ctx.parent_rule);
    install_hidden(
        vm,
        host,
        obj,
        "__ks_sheet_h",
        Value::from_i32(ctx.sheet_h.map(|v| v as i32).unwrap_or(-1)),
    );
    install_hidden(
        vm,
        host,
        obj,
        "__ks_sheet_index",
        Value::from_i32(sheet_index.map(|v| v as i32).unwrap_or(-1)),
    );
    if rule_type == 7 {
        let name = keyframes_name(&text);
        let name_val = intern_js_str(vm, &name);
        install_hidden(vm, host, obj, "__ks_name", name_val);
    }
    let value = Value::from_object(obj);
    if rule_type == 7 {
        let _ = sync_rule_children(vm, host, obj, value, true);
    }
    value
}

fn new_rule_list_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let proto = global_ctor_proto(vm, host, "CSSRuleList").or(vm.intrinsics.object_proto);
    let obj = alloc_ordinary(vm, proto);
    install_hidden(vm, host, obj, "__ks_is_rule_list", Value::TRUE);
    Value::from_object(obj)
}

pub(super) fn sheet_rule_list(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) -> Value {
    let key = format!("list{}", h.raw());
    if let Some(value) = registry_get(vm, host, &key)
        && value.is_object()
    {
        return value;
    }
    let list = new_rule_list_object(vm, host);
    registry_set(vm, host, &key, list);
    list
}

fn set_indexed_props(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    values: &[Value],
) -> Result<(), JsError> {
    let prev = get_hidden_value(vm, host, target, "__ks_idx_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    for (index, value) in values.iter().enumerate() {
        let key = intern_js_str(vm, &index.to_string());
        let desc = PropDesc::data(*value, false, true, true);
        let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), key, &desc)?;
    }
    for index in values.len()..prev {
        let atom = vm.intern(&index.to_string());
        let _ = wind::vm::delete_property(vm, host, Value::from_object(target), atom)?;
    }
    install_hidden(
        vm,
        host,
        target,
        "__ks_idx_len",
        Value::from_i32(values.len() as i32),
    );
    let len_key = intern_js_str(vm, "length");
    let desc = PropDesc::data(Value::from_i32(values.len() as i32), false, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), len_key, &desc)?;
    Ok(())
}

fn sync_rule_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    list_obj: ObjectId,
    texts: &[String],
    ctx: RuleContext,
    in_keyframes: bool,
) -> Result<Vec<Value>, JsError> {
    let mut values = Vec::with_capacity(texts.len());
    for (index, text) in texts.iter().enumerate() {
        let existing =
            get_prop_named(vm, host, Value::from_object(list_obj), &index.to_string()).ok();
        let mut reuse = None;
        if let Some(value) = existing
            && let Some(id) = value.as_object()
        {
            let old_text = hidden_text(vm, host, id, "__ks_text");
            let old_parent = get_hidden_value(vm, host, id, "__ks_parent_rule");
            if old_text == text.as_str() && old_parent == ctx.parent_rule {
                reuse = Some(value);
            }
        }
        let value = match reuse {
            Some(value) => value,
            None => create_rule_object(
                vm,
                host,
                text,
                ctx,
                if ctx.parent_rule.is_object() {
                    None
                } else {
                    Some(index as u32)
                },
                in_keyframes,
            ),
        };
        if !ctx.parent_rule.is_object()
            && let Some(rule_id) = value.as_object()
        {
            install_hidden(
                vm,
                host,
                rule_id,
                "__ks_sheet_index",
                Value::from_i32(index as i32),
            );
        }
        let key = intern_js_str(vm, &index.to_string());
        let desc = PropDesc::data(value, false, true, true);
        let _ = wind::vm::define_own_property(vm, host, Value::from_object(list_obj), key, &desc)?;
        values.push(value);
    }
    let prev = get_hidden_value(vm, host, list_obj, "__ks_idx_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    for index in texts.len()..prev {
        let atom = vm.intern(&index.to_string());
        let _ = wind::vm::delete_property(vm, host, Value::from_object(list_obj), atom)?;
    }
    install_hidden(
        vm,
        host,
        list_obj,
        "__ks_idx_len",
        Value::from_i32(texts.len() as i32),
    );
    let len_key = intern_js_str(vm, "length");
    let desc = PropDesc::data(Value::from_i32(texts.len() as i32), false, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(list_obj), len_key, &desc)?;
    Ok(values)
}

pub(super) fn normalized_sheet_rules(state: &WaveWindState, h: HostHandle) -> Vec<String> {
    match state.host_objs.get(h) {
        Some(HostObjData::StyleSheet { rules, .. }) => {
            let mut out = Vec::new();
            for raw in rules {
                out.extend(split_top_level_rules(raw));
            }
            out
        }
        _ => Vec::new(),
    }
}

pub(super) fn write_sheet_rules(state: &mut WaveWindState, h: HostHandle, rules: Vec<String>) {
    if let Some(HostObjData::StyleSheet { rules: slot, .. }) = state.host_objs.get_mut(h) {
        *slot = rules;
    }
}

pub(super) fn sheet_owner(state: &WaveWindState, h: HostHandle) -> Option<NodeId> {
    match state.host_objs.get(h) {
        Some(HostObjData::StyleSheet { owner, .. }) => *owner,
        _ => None,
    }
}

pub(super) fn refresh_style_element_text(
    state: &mut WaveWindState,
    owner: Option<NodeId>,
    rules: &[String],
) {
    let Some(node) = owner else {
        return;
    };
    let is_style = state
        .page
        .local_name(node)
        .map(|name| name.to_string())
        .is_some_and(|name| name == "style");
    if !is_style {
        return;
    }
    let css = rules.join("\n");
    if !crate::script_gate::style_element_allowed_on(&state.page, node, &css) {
        return;
    }
    state.page.set_text_content(node, &css);
    state.page.doc.update_style_element(node);
    state.page.mark_mutated();
}

fn js_array_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> usize {
    match get_prop_named(vm, host, value, "length") {
        Ok(len_val) => len_val
            .as_i32()
            .or_else(|| len_val.as_f64().map(|f| f as i32))
            .unwrap_or(0)
            .max(0) as usize,
        Err(_) => 0,
    }
}

fn sheet_meta_constructed_key(h: HostHandle) -> String {
    format!("sheet_constructed_{}", h.raw())
}

pub(super) fn sheet_meta_base_url_key(h: HostHandle) -> String {
    format!("sheet_base_url_{}", h.raw())
}

pub(super) fn sheet_meta_media_key(h: HostHandle) -> String {
    format!("sheet_media_{}", h.raw())
}

pub(super) fn sheet_meta_doc_key(h: HostHandle) -> String {
    format!("sheet_doc_{}", h.raw())
}

pub(super) fn sheet_meta_media_list_key(h: HostHandle) -> String {
    format!("sheet_media_list_{}", h.raw())
}

pub(super) fn node_sheet_key(node: NodeId) -> String {
    format!("node_sheet_{}", node.raw())
}

pub(super) fn sheet_is_constructed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
) -> bool {
    registry_get(vm, host, &sheet_meta_constructed_key(h)).is_some_and(is_truthy)
}

pub(super) fn sheet_mark_constructed(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) {
    registry_set(vm, host, &sheet_meta_constructed_key(h), Value::TRUE);
}

fn registry_str(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: &str) -> Option<String> {
    let value = registry_get(vm, host, key)?;
    Some(with_js_str(vm, value, |text| text.to_owned()))
}

fn sheet_base_url(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) -> Option<String> {
    registry_str(vm, host, &sheet_meta_base_url_key(h))
}

pub(super) fn sheet_media_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) -> String {
    registry_str(vm, host, &sheet_meta_media_key(h)).unwrap_or_default()
}

pub(super) fn sheet_constructor_doc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
) -> Option<NodeId> {
    let value = registry_get(vm, host, &sheet_meta_doc_key(h))?;
    let raw = value.as_i32()?;
    (raw >= 0).then(|| NodeId::from_raw(raw as u32)).flatten()
}

fn js_array_push(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array: Value,
    item: Value,
) -> Result<(), JsError> {
    if array.as_object().is_none() {
        return Ok(());
    }
    let push = get_prop_named(vm, host, array, "push")?;
    if wind::vm::is_callable(vm, push) {
        let _ = vm.call_value(push, array, &[item], host)?;
    }
    Ok(())
}

pub(super) fn replace_js_array_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array: Value,
    items: &[Value],
) -> Result<(), JsError> {
    let len_atom = vm.intern("length");
    let _ = wind::vm::set_property(vm, host, array, len_atom, Value::from_i32(0), false)?;
    for (index, item) in items.iter().enumerate() {
        let atom = vm.intern(&index.to_string());
        let _ = wind::vm::set_property(vm, host, array, atom, *item, false)?;
    }
    let _ = wind::vm::set_property(
        vm,
        host,
        array,
        len_atom,
        Value::from_i32(items.len() as i32),
        false,
    )?;
    Ok(())
}

pub(super) fn read_js_array_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Vec<Value> {
    let len = js_array_length(vm, host, value);
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        if let Ok(item) = get_prop_named(vm, host, value, &index.to_string()) {
            out.push(item);
        }
    }
    out
}

fn read_raw_nodes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<NodeId> {
    read_js_array_values(vm, host, value)
        .into_iter()
        .filter_map(|item| item.as_i32())
        .filter(|raw| *raw >= 0)
        .filter_map(|raw| NodeId::from_raw(raw as u32))
        .collect()
}

pub(super) fn scope_is_shadow(_vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.node_type(node) == 11)
}

pub(super) fn scope_key_for_node(vm: &Vm, node: NodeId) -> String {
    if scope_is_shadow(vm, node) {
        format!("shadow_{}", node.raw())
    } else {
        format!("doc_{}", node.raw())
    }
}

pub(super) fn register_adopted_scope(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let key = format!("adopted_scope_node_{}", node.raw());
    if registry_get(vm, host, &key).is_some() {
        return;
    }
    registry_set(vm, host, &key, Value::TRUE);
    let scopes = match registry_get(vm, host, "adopted_scopes") {
        Some(value) if value.is_object() => value,
        _ => {
            let array = make_js_array(vm, host, &[], None);
            registry_set(vm, host, "adopted_scopes", array);
            array
        }
    };
    let _ = js_array_push(vm, host, scopes, Value::from_i32(node.raw() as i32));
}

fn adopted_scope_nodes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Vec<NodeId> {
    let Some(scopes) = registry_get(vm, host, "adopted_scopes") else {
        return Vec::new();
    };
    if !scopes.is_object() {
        return Vec::new();
    }
    read_raw_nodes(vm, host, scopes)
}

pub(super) fn adopted_array_for_scope(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    scope_key: &str,
) -> Value {
    let key = format!("adopted_array_{scope_key}");
    if let Some(value) = registry_get(vm, host, &key)
        && value.is_object()
    {
        return value;
    }
    let array = make_js_array(vm, host, &[], None);
    registry_set(vm, host, &key, array);
    array
}

fn rewrite_css_urls(css: &str, base: &Url) -> String {
    let lower = css.to_ascii_lowercase();
    let mut out = String::with_capacity(css.len());
    let mut last = 0usize;
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("url(") {
        let pos = search + rel;
        let open_end = pos + 4;
        let Some(close_rel) = css[open_end..].find(')') else {
            break;
        };
        let close = open_end + close_rel;
        let inner = css[open_end..close].trim();
        let unquoted = inner
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(inner)
            .trim();
        let replacement =
            if unquoted.is_empty() || unquoted.starts_with('#') || Url::parse(unquoted).is_ok() {
                css[pos..=close].to_owned()
            } else if let Ok(joined) = base.join(unquoted) {
                format!("url(\"{}\")", joined.as_str())
            } else {
                css[pos..=close].to_owned()
            };
        out.push_str(&css[last..pos]);
        out.push_str(&replacement);
        last = close + 1;
        search = last;
    }
    out.push_str(&css[last..]);
    out
}

fn adopted_sheet_entries_for_scope(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    scope_key: &str,
) -> Vec<(String, bool)> {
    let Some(sheets) = registry_get(vm, host, &format!("adopted_array_{scope_key}")) else {
        return Vec::new();
    };
    if !sheets.is_object() {
        return Vec::new();
    }
    let items = read_js_array_values(vm, host, sheets);
    let mut entries = Vec::new();
    for item in items {
        let Some(h) = host_handle_of(vm, item) else {
            continue;
        };
        let (rules, disabled) = with_state(|s| match s.host_objs.get(h) {
            Some(HostObjData::StyleSheet { disabled, .. }) => {
                (normalized_sheet_rules(s, h), *disabled)
            }
            _ => (Vec::new(), false),
        });
        let mut css = rules.join("\n");
        if let Some(base_str) = sheet_base_url(vm, host, h)
            && let Ok(base) = Url::parse(&base_str)
        {
            css = rewrite_css_urls(&css, &base);
        }
        entries.push((css, disabled));
    }
    entries
}

fn sync_adopted_scope(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, scope_node: NodeId) {
    let scope_key = scope_key_for_node(vm, scope_node);
    let is_shadow = scope_is_shadow(vm, scope_node);
    let entries = adopted_sheet_entries_for_scope(vm, host, &scope_key);
    let mut sig = String::new();
    for (css, disabled) in &entries {
        sig.push(if *disabled { 'D' } else { 'E' });
        sig.push_str(&css.len().to_string());
        sig.push(':');
        sig.push_str(css);
        sig.push('\n');
    }
    let nodes_key = format!("adopted_nodes_{scope_key}");
    let sig_key = format!("adopted_sig_{scope_key}");
    let current = registry_str(vm, host, &sig_key).unwrap_or_default();
    let old_nodes = registry_get(vm, host, &nodes_key)
        .map(|value| read_raw_nodes(vm, host, value))
        .unwrap_or_default();
    let mut valid = current == sig;
    if valid {
        for old in &old_nodes {
            let still_present = if is_shadow {
                with_state(|s| s.page.parent_node(*old) == Some(scope_node))
            } else {
                with_state_mut(|s| s.page.doc.stylesheet_disabled(*old).is_some())
            };
            if !still_present {
                valid = false;
                break;
            }
        }
    }
    if valid {
        return;
    }
    for old in &old_nodes {
        with_state_mut(|s| {
            s.page.doc.remove_stylesheet_for_node(*old);
            if is_shadow {
                let _ = s.page.remove_child(scope_node, *old);
            }
            s.page.mark_mutated();
        });
        registry_set(
            vm,
            host,
            &format!("adopted_style_node_{}", old.raw()),
            Value::FALSE,
        );
    }
    let mut new_raws = Vec::with_capacity(entries.len());
    for (css, disabled) in &entries {
        if is_shadow {
            let style_node = with_state_mut(|s| s.page.create_element(LocalName::from("style")));
            with_state_mut(|s| {
                s.page.set_text_content(style_node, css);
                let _ = s.page.append_child(scope_node, style_node);
                if crate::script_gate::style_element_allowed_on(&s.page, style_node, css) {
                    s.page.doc.update_style_element(style_node);
                }
                s.page.mark_mutated();
            });
            if *disabled {
                with_state_mut(|s| {
                    s.page.doc.set_stylesheet_disabled(style_node, true);
                    s.page.mark_mutated();
                });
            }
            registry_set(
                vm,
                host,
                &format!("adopted_style_node_{}", style_node.raw()),
                Value::TRUE,
            );
            new_raws.push(style_node.raw() as i32);
        } else {
            let style_node = with_state_mut(|s| s.page.create_element(LocalName::from("div")));
            with_state_mut(|s| {
                s.page
                    .doc
                    .insert_stylesheet_at(style_node, css, None, usize::MAX);
                if *disabled {
                    s.page.doc.set_stylesheet_disabled(style_node, true);
                }
                s.page.mark_mutated();
            });
            registry_set(
                vm,
                host,
                &format!("adopted_style_node_{}", style_node.raw()),
                Value::TRUE,
            );
            new_raws.push(style_node.raw() as i32);
        }
    }
    with_state_mut(|s| {
        s.page.doc.request_full_restyle();
        s.page.mark_mutated();
    });
    let raw_values: Vec<Value> = new_raws.iter().map(|raw| Value::from_i32(*raw)).collect();
    let nodes_value = make_js_array(vm, host, &raw_values, None);
    registry_set(vm, host, &nodes_key, nodes_value);
    let sig_value = intern_js_str(vm, &sig);
    registry_set(vm, host, &sig_key, sig_value);
}

pub(super) fn sync_adopted_style_sheets(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let scopes = adopted_scope_nodes(vm, host);
    for node in scopes {
        sync_adopted_scope(vm, host, node);
    }
}

pub(super) fn sheet_namespaces(
    state: &WaveWindState,
    h: HostHandle,
) -> (Option<String>, Vec<(String, String)>) {
    let mut default_ns = None;
    let mut prefixes = Vec::new();
    for rule in normalized_sheet_rules(state, h) {
        if let Some((prefix, url)) = parse_namespace_rule(&rule) {
            match prefix {
                Some(prefix) => prefixes.push((prefix, url)),
                None => default_ns = Some(url),
            }
        }
    }
    (default_ns, prefixes)
}

pub(super) fn sync_sheet_rule_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    sheet_value: Value,
) -> Result<Value, JsError> {
    let list = sheet_rule_list(vm, host, h);
    let list_obj = list.as_object().expect("rule list object");
    let texts = with_state(|s| normalized_sheet_rules(s, h));
    let ctx = RuleContext {
        parent_sheet: sheet_value,
        parent_rule: Value::NULL,
        sheet_h: Some(h.raw()),
    };
    sync_rule_list(vm, host, list_obj, &texts, ctx, false)?;
    Ok(list)
}

pub(super) fn sync_rule_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    rule_obj: ObjectId,
    rule_value: Value,
    in_keyframes: bool,
) -> Result<Vec<Value>, JsError> {
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let parent_type = get_hidden_value(vm, host, rule_obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    let mut texts = split_top_level_rules(rule_body(&text));
    if parent_type == PAGE_RULE_TYPE {
        texts.retain(|segment| at_keyword(segment).is_some_and(|kw| is_margin_rule_name(&kw)));
    }
    let existing = get_hidden_value(vm, host, rule_obj, "__ks_rules_list");
    let list_value = if existing.is_object() {
        existing
    } else {
        let list = new_rule_list_object(vm, host);
        install_hidden(vm, host, rule_obj, "__ks_rules_list", list);
        list
    };
    let list_obj = list_value.as_object().expect("rule list object");
    let parent_sheet = get_hidden_value(vm, host, rule_obj, "__ks_parent_sheet");
    let raw_h = get_hidden_value(vm, host, rule_obj, "__ks_sheet_h")
        .as_i32()
        .unwrap_or(-1);
    let sheet_h = if raw_h >= 0 { Some(raw_h as u32) } else { None };
    let ctx = RuleContext {
        parent_sheet,
        parent_rule: rule_value,
        sheet_h,
    };
    let values = sync_rule_list(vm, host, list_obj, &texts, ctx, in_keyframes)?;
    if in_keyframes {
        set_indexed_props(vm, host, rule_obj, &values)?;
    }
    Ok(values)
}

pub(super) fn style_decl_for_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    rule_obj: ObjectId,
) -> Result<Value, JsError> {
    let existing = get_hidden_value(vm, host, rule_obj, "__ks_style");
    if existing.is_object() {
        return Ok(existing);
    }
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let rule_type = get_hidden_value(vm, host, rule_obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    let raw_body = rule_body(&text);
    let body = if rule_type == PAGE_RULE_TYPE {
        let declarations: Vec<String> = split_top_level_rules(raw_body)
            .into_iter()
            .filter(|segment| at_keyword(segment).is_none())
            .collect();
        declarations.join(" ")
    } else {
        raw_body.to_owned()
    };
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("div")));
    with_state_mut(|s| {
        let _ = inline_set_css_text(&mut s.page, node, &body);
    });
    let style = get_or_create_style_decl(vm, node);
    install_hidden(vm, host, rule_obj, "__ks_style", style);
    registry_set(
        vm,
        host,
        &format!("rule_style_node_{}", node.raw()),
        Value::from_object(rule_obj),
    );
    Ok(style)
}

fn parent_rule_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    rule_obj: ObjectId,
) -> Option<ObjectId> {
    get_hidden_value(vm, host, rule_obj, "__ks_parent_rule").as_object()
}

fn propagate_nested_rule_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    rule_obj: ObjectId,
    old_text: &str,
    new_text: &str,
) {
    let mut old_child = old_text.to_owned();
    let mut new_child = new_text.to_owned();
    let mut current = rule_obj;
    while let Some(parent) = parent_rule_object(vm, host, current) {
        let parent_text = hidden_text(vm, host, parent, "__ks_text");
        let mut found = false;
        let replaced: Vec<String> = split_top_level_rules(rule_body(&parent_text))
            .into_iter()
            .map(|segment| {
                if segment == old_child {
                    found = true;
                    new_child.clone()
                } else {
                    segment
                }
            })
            .collect();
        if !found {
            break;
        }
        let prelude = rule_prelude(&parent_text);
        let next_text = normalize_css_text(&format!("{prelude} {{ {} }}", replaced.join(" ")));
        let _ = update_sheet_rule_text(vm, host, parent, &next_text);
        old_child = parent_text;
        new_child = next_text;
        current = parent;
    }
}

pub(super) fn sync_rule_from_style_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let Some(rule_value) = registry_get(vm, host, &format!("rule_style_node_{}", node.raw()))
    else {
        return;
    };
    let Some(rule_obj) = rule_value.as_object() else {
        return;
    };
    let old_text = hidden_text(vm, host, rule_obj, "__ks_text");
    let body = with_state_mut(|s| inline_get_css_text(&mut s.page, node));
    let prelude = old_text.split('{').next().unwrap_or("").trim();
    let new_text = normalize_css_text(&format!("{prelude} {{ {body} }}"));
    if new_text != old_text {
        let _ = update_sheet_rule_text(vm, host, rule_obj, &new_text);
        propagate_nested_rule_text(vm, host, rule_obj, &old_text, &new_text);
    }
}
