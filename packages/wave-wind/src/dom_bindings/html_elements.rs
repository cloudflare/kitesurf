// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Link, script, style and image element bindings plus shared constructors.

use markup5ever::LocalName;
use wave_dom::element::ReplacedData;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{HostObjData, alloc_host_with_proto, make_js_array, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveNode};

use super::helpers::{
    arg, arg_bool, arg_i32, arg_str, arg_u32, attr_bool, attr_reflect_get, attr_string,
    element_tag, get_internal, get_prop_bool, node_children, resolve_url_attr, resolved_promise,
    set_attr_raw, set_bool_attr, set_internal, str_of, str_value, this_node, wrap_node,
};
use super::macros::{attr_string_getter, attr_string_setter, bool_attr_getter, bool_attr_setter};
use super::named_props::sync_named_after_attr;

pub(super) fn split_css_rules(css: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (idx, ch) in css.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth <= 0 {
                    let end = idx + ch.len_utf8();
                    let rule = css[start..end].trim();
                    if !rule.is_empty() {
                        rules.push(rule.to_owned());
                    }
                    start = end;
                    depth = 0;
                }
            }
            _ => {}
        }
    }
    if start < css.len() {
        let rest = css[start..].trim();
        if !rest.is_empty() {
            rules.push(rest.to_owned());
        }
    }
    rules
}

pub(super) fn style_sheet_object(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    href: Option<String>,
    css: &str,
    disabled: bool,
) -> Value {
    let rules = split_css_rules(css);
    let (handle, proto) = with_state_mut(|s| {
        let handle = s.host_objs.alloc(HostObjData::StyleSheet {
            owner: Some(node),
            href,
            disabled,
            rules,
        });
        (handle, s.protos.css_style_sheet)
    });
    Value::from_object(alloc_host_with_proto(vm, handle, proto))
}

pub(super) fn style_sheet_for(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
    is_style: bool,
) -> Value {
    if let Some(cached) = get_internal(vm, host, this, "__ks_sheet")
        && cached.is_object()
    {
        return cached;
    }
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
    let (href, css) = if is_style {
        let css = with_state(|s| s.page.text_content(node));
        (None, css)
    } else {
        let href = attr_string(vm, node, "href");
        let resolved = href.as_deref().map(|raw| {
            with_state(|s| s.resolve_url(raw))
                .map(|u| u.to_string())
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
    let sheet = style_sheet_object(vm, host, node, href, &css, disabled);
    set_internal(vm, host, this, "__ks_sheet", sheet);
    sheet
}

pub(super) fn link_href_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let href = resolve_url_attr(vm, node, "href");
    Ok(str_value(vm, &href))
}
pub(super) fn link_href_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "href", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(link_rel_get, "rel");
attr_string_setter!(link_rel_set, "rel");
attr_string_getter!(link_as_get, "as");
attr_string_setter!(link_as_set, "as");
attr_string_getter!(link_media_get, "media");
attr_string_setter!(link_media_set, "media");
attr_string_getter!(link_type_get, "type");
attr_string_setter!(link_type_set, "type");
attr_string_getter!(link_cross_origin_get, "crossorigin");
attr_string_setter!(link_cross_origin_set, "crossorigin");
attr_string_getter!(link_integrity_get, "integrity");
attr_string_setter!(link_integrity_set, "integrity");

pub(super) fn link_disabled_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
    Ok(if disabled { Value::TRUE } else { Value::FALSE })
}
pub(super) fn link_disabled_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = arg_bool(vm, args, 0);
    with_state_mut(|s| {
        s.page.doc.set_stylesheet_disabled(node, disabled);
        s.page.mark_mutated();
    });
    Ok(Value::UNDEFINED)
}
pub(super) fn link_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(style_sheet_for(vm, host, this, node, false))
}

pub(super) fn script_src_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
pub(super) fn script_src_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "src", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(script_type_get, "type");
attr_string_setter!(script_type_set, "type");
bool_attr_getter!(script_async_get, "async");
bool_attr_setter!(script_async_set, "async");
bool_attr_getter!(script_defer_get, "defer");
bool_attr_setter!(script_defer_set, "defer");
bool_attr_getter!(script_no_module_get, "nomodule");
bool_attr_setter!(script_no_module_set, "nomodule");
attr_string_getter!(script_cross_origin_get, "crossorigin");
attr_string_setter!(script_cross_origin_set, "crossorigin");
attr_string_getter!(script_integrity_get, "integrity");
attr_string_setter!(script_integrity_set, "integrity");
attr_string_getter!(script_charset_get, "charset");
attr_string_setter!(script_charset_set, "charset");
pub(super) fn script_text_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}
pub(super) fn script_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| s.page.set_text_content(node, &text));
    Ok(Value::UNDEFINED)
}

attr_string_getter!(style_media_get, "media");
attr_string_setter!(style_media_set, "media");
attr_string_getter!(style_type_get, "type");
attr_string_setter!(style_type_set, "type");
pub(super) fn style_disabled_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
    Ok(if disabled { Value::TRUE } else { Value::FALSE })
}
pub(super) fn style_disabled_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = arg_bool(vm, args, 0);
    with_state_mut(|s| {
        s.page.doc.set_stylesheet_disabled(node, disabled);
        s.page.mark_mutated();
    });
    Ok(Value::UNDEFINED)
}
pub(super) fn style_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(style_sheet_for(vm, host, this, node, true))
}

// ---------------------------------------------------------------------------
// HTMLImageElement
// ---------------------------------------------------------------------------

pub(super) fn image_replaced_info(_vm: &Vm, node: NodeId) -> Option<(f32, f32, bool, bool)> {
    with_state(|s| {
        s.page
            .doc
            .element(node)
            .and_then(|el| el.replaced())
            .and_then(|data| match data {
                ReplacedData::Image(img) => Some((
                    img.natural_width,
                    img.natural_height,
                    img.loaded,
                    img.failed,
                )),
                _ => None,
            })
    })
}

pub(super) fn image_src_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
pub(super) fn image_src_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "src", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(image_alt_get, "alt");
attr_string_setter!(image_alt_set, "alt");
attr_string_getter!(image_srcset_get, "srcset");
attr_string_setter!(image_srcset_set, "srcset");
attr_string_getter!(image_sizes_get, "sizes");
attr_string_setter!(image_sizes_set, "sizes");
attr_string_getter!(image_name_get, "name");
attr_string_setter!(image_name_set, "name");
attr_string_getter!(object_name_get, "name");
attr_string_setter!(object_name_set, "name");
attr_string_getter!(embed_name_get, "name");
attr_string_setter!(embed_name_set, "name");
attr_string_getter!(image_loading_get, "loading");
attr_string_setter!(image_loading_set, "loading");
attr_string_getter!(image_decoding_get, "decoding");
attr_string_setter!(image_decoding_set, "decoding");

pub(super) fn image_width_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(raw) = attr_string(vm, node, "width")
        && let Ok(n) = raw.trim().parse::<i32>()
    {
        return Ok(Value::from_i32(n));
    }
    let natural = image_replaced_info(vm, node).map(|i| i.0).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(natural)))
}
pub(super) fn image_width_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_i32(vm, host, args, 0);
    set_attr_raw(vm, node, "width", &n.to_string());
    Ok(Value::UNDEFINED)
}
pub(super) fn image_height_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(raw) = attr_string(vm, node, "height")
        && let Ok(n) = raw.trim().parse::<i32>()
    {
        return Ok(Value::from_i32(n));
    }
    let natural = image_replaced_info(vm, node).map(|i| i.1).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(natural)))
}
pub(super) fn image_height_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_i32(vm, host, args, 0);
    set_attr_raw(vm, node, "height", &n.to_string());
    Ok(Value::UNDEFINED)
}
pub(super) fn image_complete_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = attr_string(vm, node, "src").unwrap_or_default();
    if src.is_empty() {
        return Ok(Value::TRUE);
    }
    if let Some((_, _, loaded, failed)) = image_replaced_info(vm, node) {
        return Ok(if loaded || failed {
            Value::TRUE
        } else {
            Value::FALSE
        });
    }
    let resolved = resolve_url_attr(vm, node, "src");
    let preloaded = with_state(|s| s.preloaded_resources.contains_key(&resolved));
    Ok(if preloaded { Value::TRUE } else { Value::FALSE })
}
pub(super) fn image_natural_width_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let w = image_replaced_info(vm, node).map(|i| i.0).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(w)))
}
pub(super) fn image_natural_height_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let h = image_replaced_info(vm, node).map(|i| i.1).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(h)))
}
pub(super) fn image_current_src_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
pub(super) fn image_decode(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(resolved_promise(vm, host, Value::UNDEFINED))
}

pub(super) fn image_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("img")));
    if args.first().is_some_and(|v| !v.is_undefined()) {
        let w = arg_u32(vm, host, args, 0);
        set_attr_raw(vm, node, "width", &w.to_string());
    }
    if args.get(1).is_some_and(|v| !v.is_undefined()) {
        let h = arg_u32(vm, host, args, 1);
        set_attr_raw(vm, node, "height", &h.to_string());
    }
    Ok(wrap_node(vm, node))
}

pub(super) fn option_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("option")));
    if args.first().is_some_and(|v| !v.is_undefined()) {
        let text = arg_str(vm, host, args, 0);
        with_state_mut(|s| s.page.set_text_content(node, &text));
    }
    if args.get(1).is_some_and(|v| !v.is_undefined()) {
        let value = arg_str(vm, host, args, 1);
        set_attr_raw(vm, node, "value", &value);
    }
    if arg_bool(vm, args, 2) {
        set_attr_raw(vm, node, "selected", "");
    }
    if arg_bool(vm, args, 3) {
        set_attr_raw(vm, node, "selected", "");
    }
    Ok(wrap_node(vm, node))
}

pub(super) fn audio_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("audio")));
    if args.first().is_some_and(|v| !v.is_undefined()) {
        let src = arg_str(vm, host, args, 0);
        set_attr_raw(vm, node, "src", &src);
    }
    Ok(wrap_node(vm, node))
}

fn slot_assigned_node_ids(_vm: &mut Vm, slot: NodeId) -> Vec<NodeId> {
    with_state_mut(|s| {
        s.page.doc.flush_slot_assignments();
        s.page
            .doc
            .assigned_nodes(slot)
            .map(|nodes| nodes.to_vec())
            .unwrap_or_default()
    })
}

fn flatten_slot_nodes(vm: &mut Vm, slot: NodeId) -> Vec<NodeId> {
    let assigned = slot_assigned_node_ids(vm, slot);
    if assigned.is_empty() {
        return node_children(vm, slot);
    }
    let mut out = Vec::new();
    for child in assigned {
        if element_tag(vm, child) == "slot" {
            out.extend(flatten_slot_nodes(vm, child));
        } else {
            out.push(child);
        }
    }
    out
}

fn slot_nodes_from_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Vec<NodeId>, JsError> {
    let node = this_node(vm, this)?;
    let options = arg(args, 0);
    let flatten = options.is_object() && get_prop_bool(vm, host, options, "flatten");
    if flatten {
        Ok(flatten_slot_nodes(vm, node))
    } else {
        Ok(slot_assigned_node_ids(vm, node))
    }
}

pub(super) fn slot_assigned_nodes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let nodes = slot_nodes_from_args(vm, host, this, args)?;
    let items: Vec<Value> = nodes.into_iter().map(|n| wrap_node(vm, n)).collect();
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn slot_assigned_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let nodes = slot_nodes_from_args(vm, host, this, args)?;
    let items: Vec<Value> = nodes
        .into_iter()
        .filter(|&n| with_state(|s| s.page.doc.is_element(n)))
        .map(|n| wrap_node(vm, n))
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

attr_string_getter!(slot_name_get, "name");
attr_string_setter!(slot_name_set, "name");

pub(super) fn slot_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("slot")));
    Ok(wrap_node(vm, node))
}
