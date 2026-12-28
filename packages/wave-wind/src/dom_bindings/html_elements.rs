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
use crate::state::{
    HostObjData, PendingResourceLoad, alloc_host_with_proto, make_js_array, with_state,
    with_state_mut,
};
use crate::traits::{WaveDocument, WaveElement, WaveNode};
use crate::wind_interface;

use super::document::script_supports;
use super::form_elements::{
    DECODING_KEYWORDS, FETCH_PRIORITY_KEYWORDS, LINK_AS_KEYWORDS, LOADING_KEYWORDS,
    REFERRER_POLICY_KEYWORDS, cross_origin_attr_pair, enum_attr_pair, null_empty_attr_pair,
    unsigned_long_attr_get, unsigned_long_attr_pair, url_attr_get, url_attr_pair,
};
use super::helpers::{
    arg, arg_bool, arg_str, arg_u32, arg_webidl_u32, attr_reflect_get, attr_string, ctor_illegal,
    element_tag, get_internal, get_prop_bool, node_children, remove_attr_raw, resolve_url_attr,
    resolved_promise, set_attr_raw, set_internal, str_of, str_value, this_node, wrap_node,
};
use super::html_element::parse_html_integer;
use super::iframe::{
    attr_token_list_get, attr_token_list_set, link_sizes_get, link_sizes_set, output_html_for_get,
    output_html_for_set,
};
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
    Ok(url_attr_get(vm, node, "href"))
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
pub(super) fn link_disabled_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let disabled = with_state(|s| s.page.has_attribute(node, &LocalName::from("disabled")));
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
    let has_attr = with_state(|s| s.page.has_attribute(node, &LocalName::from("disabled")));
    if disabled {
        if !has_attr {
            set_attr_raw(vm, node, "disabled", "");
        }
        with_state_mut(|s| {
            s.page.doc.set_stylesheet_disabled(node, true);
            s.page.mark_mutated();
        });
    } else if has_attr {
        remove_attr_raw(vm, node, "disabled");
        with_state_mut(|s| {
            s.page.doc.note_enabled_link(node);
            s.page.doc.set_stylesheet_disabled(node, false);
            s.page.mark_mutated();
        });
    }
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
    Ok(url_attr_get(vm, node, "src"))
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
    Ok(url_attr_get(vm, node, "src"))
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
    let resolved = resolve_url_attr(vm, node, "src");
    queue_image_load(node, resolved);
    Ok(Value::UNDEFINED)
}

/// Replaces any pending load for `node` and queues a fetchable URL, so detached `<img>` elements
/// still get loaded and fire `load` even when never inserted into the document.
fn queue_image_load(node: NodeId, url: String) {
    let lower = url.to_ascii_lowercase();
    let valid = !url.trim().is_empty()
        && (lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("data:"));
    let node_raw = node.raw();
    with_state_mut(|s| {
        let stale: Vec<u32> = s
            .pending_image_loads
            .iter()
            .filter(|load| load.node_raw == node_raw)
            .map(|load| load.id)
            .collect();
        s.pending_image_loads
            .retain(|load| load.node_raw != node_raw);
        for id in stale {
            s.dispatched_image_loads.remove(&id);
        }
        if !valid {
            return;
        }
        let id = s.next_resource_load_id;
        s.next_resource_load_id = id.wrapping_add(1);
        s.pending_image_loads.push(PendingResourceLoad {
            id,
            node_raw,
            url,
            is_module: false,
        });
    });
}
fn image_dimension_attr(vm: &mut Vm, node: NodeId, attr: &str) -> Option<i32> {
    let raw = attr_string(vm, node, attr)?;
    let n = parse_html_integer(&raw)?;
    if !(0..=i64::from(i32::MAX)).contains(&n) {
        return None;
    }
    Some(n as i32)
}

pub(super) fn image_width_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(n) = image_dimension_attr(vm, node, "width") {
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
    let u = arg_webidl_u32(vm, host, args, 0);
    let n = if u > i32::MAX as u32 { 0 } else { u as i32 };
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
    if let Some(n) = image_dimension_attr(vm, node, "height") {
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
    let u = arg_webidl_u32(vm, host, args, 0);
    let n = if u > i32::MAX as u32 { 0 } else { u as i32 };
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

pub(super) fn canvas_width_attr_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(unsigned_long_attr_get(vm, node, "width", 300))
}

pub(super) fn canvas_height_attr_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(unsigned_long_attr_get(vm, node, "height", 150))
}

fn canvas_dimension_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    attr: &str,
    default: i32,
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let u = arg_webidl_u32(vm, host, args, 0);
    let n = if u > i32::MAX as u32 {
        default
    } else {
        u as i32
    };
    set_attr_raw(vm, node, attr, &n.to_string());
    let width = attr_string(vm, node, "width")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(300);
    let height = attr_string(vm, node, "height")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(150);
    super::canvas_media::canvas2d::reset_canvas_size(node, width, height);
    crate::webgl::resize_canvas(node, width, height);
    Ok(Value::UNDEFINED)
}

pub(super) fn canvas_width_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    canvas_dimension_attr_set(vm, host, this, args, "width", 300)
}

pub(super) fn canvas_height_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    canvas_dimension_attr_set(vm, host, this, args, "height", 150)
}

macro_rules! document_body_attr_pair {
    ($get:ident, $set:ident, $attr:literal) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let doc = this_node(vm, this)?;
            let body = with_state(|s| s.page.body_element_of(doc));
            Ok(match body {
                Some(body) => attr_reflect_get(vm, body, $attr),
                None => str_value(vm, ""),
            })
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let doc = this_node(vm, this)?;
            let Some(body) = with_state(|s| s.page.body_element_of(doc)) else {
                return Ok(Value::UNDEFINED);
            };
            let value = if arg(args, 0).is_null() {
                String::new()
            } else {
                str_of(vm, host, arg(args, 0))
            };
            set_attr_raw(vm, body, $attr, &value);
            Ok(Value::UNDEFINED)
        }
    };
}

document_body_attr_pair!(doc_fg_color_get, doc_fg_color_set, "text");
document_body_attr_pair!(doc_link_color_get, doc_link_color_set, "link");
document_body_attr_pair!(doc_vlink_color_get, doc_vlink_color_set, "vlink");
document_body_attr_pair!(doc_alink_color_get, doc_alink_color_set, "alink");
document_body_attr_pair!(doc_bg_color_get, doc_bg_color_set, "bgcolor");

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
    set_attr_raw(vm, node, "preload", "auto");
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

pub(super) fn slot_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("slot")));
    Ok(wrap_node(vm, node))
}

pub(super) fn name_attr_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "name"))
}

pub(super) fn name_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    set_attr_raw(vm, node, "name", &value);
    sync_named_after_attr(vm, host, node);
    Ok(Value::UNDEFINED)
}

enum_attr_pair!(link_as_get, link_as_set, "as", LINK_AS_KEYWORDS, "", "");
enum_attr_pair!(
    link_referrer_policy_get,
    link_referrer_policy_set,
    "referrerpolicy",
    REFERRER_POLICY_KEYWORDS,
    "",
    ""
);
enum_attr_pair!(
    link_fetch_priority_get,
    link_fetch_priority_set,
    "fetchpriority",
    FETCH_PRIORITY_KEYWORDS,
    "auto",
    "auto"
);
cross_origin_attr_pair!(link_cross_origin_get, link_cross_origin_set);

pub(super) fn blocking_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    attr_token_list_get(vm, host, this, "blocking")
}
pub(super) fn blocking_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    attr_token_list_set(vm, host, this, args, "blocking")
}

enum_attr_pair!(
    script_fetch_priority_get,
    script_fetch_priority_set,
    "fetchpriority",
    FETCH_PRIORITY_KEYWORDS,
    "auto",
    "auto"
);
cross_origin_attr_pair!(script_cross_origin_get, script_cross_origin_set);
enum_attr_pair!(
    script_referrer_policy_get,
    script_referrer_policy_set,
    "referrerpolicy",
    REFERRER_POLICY_KEYWORDS,
    "",
    ""
);

wind_interface! {
    pub(super) fn install_link_proto(vm, host, proto) {
        ctor "HTMLLinkElement" => ctor_illegal;
        prop "href" => (link_href_get, link_href_set);
        reflect {
            string "rel" => "rel";
            string "media" => "media";
            string "type" => "type";
            string "integrity" => "integrity";
            string "hreflang" => "hreflang";
            string "imageSrcset" => "imagesrcset";
            string "imageSizes" => "imagesizes";
            string "charset" => "charset";
            string "rev" => "rev";
            string "target" => "target";
        }
        prop "as" => (link_as_get, link_as_set);
        prop "crossOrigin" => (link_cross_origin_get, link_cross_origin_set);
        prop "referrerPolicy" => (
            link_referrer_policy_get,
            link_referrer_policy_set
        );
        prop "fetchPriority" => (
            link_fetch_priority_get,
            link_fetch_priority_set
        );
        prop "blocking" => (blocking_get, blocking_set);
        prop "disabled" => (link_disabled_get, link_disabled_set);
        prop "sizes" => (link_sizes_get, link_sizes_set);
        readonly "sheet" => link_sheet_get;
    }
}

wind_interface! {
    pub(super) fn install_output_proto(vm, host, proto) {
        ctor "HTMLOutputElement" => ctor_illegal;
        prop "htmlFor" => (output_html_for_get, output_html_for_set);
        prop "name" => (name_attr_get, name_attr_set);
    }
}

wind_interface! {
    pub(super) fn install_script_proto(vm, host, proto) {
        prop "src" => (script_src_get, script_src_set);
        reflect {
            string "type" => "type";
            bool "async" => "async";
            bool "defer" => "defer";
            bool "noModule" => "nomodule";
            string "integrity" => "integrity";
            string "charset" => "charset";
            string "event" => "event";
            string "htmlFor" => "for";
        }
        prop "crossOrigin" => (script_cross_origin_get, script_cross_origin_set);
        prop "fetchPriority" => (
            script_fetch_priority_get,
            script_fetch_priority_set
        );
        prop "blocking" => (blocking_get, blocking_set);
        prop "text" => (script_text_get, script_text_set);
    }
}

wind_interface! {
    pub(super) fn install_script_referrer_policy(vm, host, proto) {
        prop "referrerPolicy" => (
            script_referrer_policy_get,
            script_referrer_policy_set
        );
    }
}

wind_interface! {
    pub(super) fn install_script_ctor(vm, host, proto) {
        method "supports" => script_supports;
    }
}

wind_interface! {
    pub(super) fn install_style_proto(vm, host, proto) {
        ctor "HTMLStyleElement" => ctor_illegal;
        reflect {
            string "media" => "media";
            string "type" => "type";
        }
        prop "blocking" => (blocking_get, blocking_set);
        prop "disabled" => (style_disabled_get, style_disabled_set);
        readonly "sheet" => style_sheet_get;
    }
}

enum_attr_pair!(
    image_decoding_get,
    image_decoding_set,
    "decoding",
    DECODING_KEYWORDS,
    "auto",
    "auto"
);
enum_attr_pair!(
    image_loading_get,
    image_loading_set,
    "loading",
    LOADING_KEYWORDS,
    "eager",
    "eager"
);
enum_attr_pair!(
    image_fetch_priority_get,
    image_fetch_priority_set,
    "fetchpriority",
    FETCH_PRIORITY_KEYWORDS,
    "auto",
    "auto"
);
enum_attr_pair!(
    image_referrer_policy_get,
    image_referrer_policy_set,
    "referrerpolicy",
    REFERRER_POLICY_KEYWORDS,
    "",
    ""
);
cross_origin_attr_pair!(image_cross_origin_get, image_cross_origin_set);
null_empty_attr_pair!(image_border_get, image_border_set, "border");
url_attr_pair!(image_long_desc_get, image_long_desc_set, "longdesc");
url_attr_pair!(image_lowsrc_get, image_lowsrc_set, "lowsrc");
unsigned_long_attr_pair!(image_hspace_get, image_hspace_set, "hspace", 0);
unsigned_long_attr_pair!(image_vspace_get, image_vspace_set, "vspace", 0);

wind_interface! {
    pub(super) fn install_image_proto(vm, host, proto) {
        ctor "HTMLImageElement" => image_ctor;
        prop "name" => (name_attr_get, name_attr_set);
        prop "src" => (image_src_get, image_src_set);
        reflect {
            string "alt" => "alt";
            string "srcset" => "srcset";
            string "sizes" => "sizes";
            string "useMap" => "usemap";
            string "align" => "align";
            bool "isMap" => "ismap";
        }
        prop "loading" => (image_loading_get, image_loading_set);
        prop "decoding" => (image_decoding_get, image_decoding_set);
        prop "crossOrigin" => (image_cross_origin_get, image_cross_origin_set);
        prop "referrerPolicy" => (
            image_referrer_policy_get,
            image_referrer_policy_set
        );
        prop "fetchPriority" => (
            image_fetch_priority_get,
            image_fetch_priority_set
        );
        prop "border" => (image_border_get, image_border_set);
        prop "longDesc" => (image_long_desc_get, image_long_desc_set);
        prop "lowsrc" => (image_lowsrc_get, image_lowsrc_set);
        prop "hspace" => (image_hspace_get, image_hspace_set);
        prop "vspace" => (image_vspace_get, image_vspace_set);
        prop "width" => (image_width_get, image_width_set);
        prop "height" => (image_height_get, image_height_set);
        readonly "complete" => image_complete_get;
        readonly "naturalWidth" => image_natural_width_get;
        readonly "naturalHeight" => image_natural_height_get;
        readonly "currentSrc" => image_current_src_get;
        method "decode" => image_decode;
    }
}

wind_interface! {
    pub(super) fn install_object_proto(vm, host, proto) {
        ctor "HTMLObjectElement" => ctor_illegal;
        prop "name" => (name_attr_get, name_attr_set);
    }
}

url_attr_pair!(embed_src_get, embed_src_set, "src");

wind_interface! {
    pub(super) fn install_embed_proto(vm, host, proto) {
        ctor "HTMLEmbedElement" => ctor_illegal;
        prop "name" => (name_attr_get, name_attr_set);
        prop "src" => (embed_src_get, embed_src_set);
        reflect {
            string "type" => "type";
            string "width" => "width";
            string "height" => "height";
            string "align" => "align";
        }
    }
}

wind_interface! {
    pub(super) fn install_slot_proto_base(vm, host, proto) {
        ctor "HTMLSlotElement" => slot_ctor;
        prop "name" => (name_attr_get, name_attr_set);
        method "assignedNodes" => slot_assigned_nodes;
        method "assignedElements" => slot_assigned_elements;
    }
}

pub(super) fn install_slot_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: wind::value::ObjectId,
) {
    install_slot_proto_base(vm, host, proto);
    super::forms::install_form_extras_all(vm, host);
    super::element_ops::install_element_extras(vm, host);
}
