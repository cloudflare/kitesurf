// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM, runtime, page and CSS CDP handlers.

use std::rc::Rc;

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::{NodeId, Viewport};
use wave_layout::geometry::PhysicalRect;
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::{StateGuard, WaveWindHost, WaveWindState};
use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WaveNode, WavePage};

use super::dispatch::{
    node_id_list, opt_bool, opt_f64, opt_i64, opt_str, optional_scope_node, raw_node_id_param,
    require_node, require_str,
};
use super::json::{CdpError, CdpResult, Json, json_obj};
use super::runtime::{format_remote_object, lookup_remote_object};

const COMPUTED_STYLE_PROPS: &[&str] = &[
    "display",
    "position",
    "visibility",
    "opacity",
    "color",
    "background-color",
    "background-image",
    "font-size",
    "font-weight",
    "font-style",
    "font-family",
    "line-height",
    "letter-spacing",
    "text-align",
    "text-transform",
    "white-space",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "overflow-x",
    "overflow-y",
    "z-index",
    "box-sizing",
    "flex-direction",
    "align-items",
    "justify-content",
    "pointer-events",
    "cursor",
    "transform",
    "float",
    "clear",
    "direction",
    "top",
    "right",
    "bottom",
    "left",
];

pub(super) fn local_name_string(page: &WavePage, node: NodeId) -> String {
    match page.local_name(node) {
        Some(name) => {
            let text: &str = name.as_ref();
            text.to_owned()
        }
        None => String::new(),
    }
}

fn node_attributes_json(page: &WavePage, node: NodeId) -> Json {
    let mut attrs = Vec::new();
    for name in page.attribute_names(node) {
        let value = page
            .get_attribute(node, &LocalName::from(name.as_str()))
            .map(|(_, value)| value.to_owned())
            .unwrap_or_default();
        attrs.push(Json::String(name));
        attrs.push(Json::String(value));
    }
    Json::Array(attrs)
}

fn serialize_node(
    page: &WavePage,
    node: NodeId,
    depth: i64,
    document_url: Option<&str>,
    pierce: bool,
) -> Json {
    let node_type = page.node_type(node);
    let children = page.child_nodes(node);
    let raw = f64::from(node.raw());
    let (node_name, local_name, node_value) = node_identity(page, node, node_type);
    let mut fields = vec![
        ("nodeId", Json::Number(raw)),
        ("backendNodeId", Json::Number(raw)),
        ("nodeType", Json::Number(f64::from(node_type))),
        ("nodeName", Json::String(node_name)),
        ("localName", Json::String(local_name.clone())),
        ("nodeValue", Json::String(node_value)),
    ];
    if let Some(url) = document_url
        && node_type == 9
    {
        fields.push(("documentURL", Json::String(url.to_owned())));
    }
    if node_type == 1 {
        fields.push(("attributes", node_attributes_json(page, node)));
    }
    if node_type == 1
        && local_name == "iframe"
        && page.namespace(node).is_some_and(|ns| ns.is_html())
    {
        append_iframe_fields(&mut fields, page, node, depth, pierce);
    }
    fields.push(("childNodeCount", Json::Number(children.len() as f64)));
    append_children(&mut fields, page, children, depth, pierce);
    json_obj(fields)
}

fn append_iframe_fields(
    fields: &mut Vec<(&str, Json)>,
    page: &WavePage,
    node: NodeId,
    depth: i64,
    pierce: bool,
) {
    let record = super::frames::lookup_owner_in(page, node.raw());
    let frame_id = match &record {
        Some(record) => record.frame_id.clone(),
        None => format!("iframe:{}", node.raw()),
    };
    fields.push(("frameId", Json::String(frame_id)));
    let Some(record) = record else {
        return;
    };
    if record.cross_origin || (depth == 0 && !pierce) {
        return;
    }
    let Some(doc_root) = record.content_doc_root else {
        return;
    };
    let child_depth = if depth < 0 { -1 } else { depth - 1 };
    let content_doc = serialize_node(page, doc_root, child_depth, Some(&record.url), pierce);
    fields.push(("contentDocument", content_doc));
}

fn node_identity(page: &WavePage, node: NodeId, node_type: u16) -> (String, String, String) {
    match node_type {
        1 => element_identity(page, node),
        3 => ("#text".to_owned(), String::new(), page.text_content(node)),
        7 => (
            "#processing-instruction".to_owned(),
            String::new(),
            page.text_content(node),
        ),
        8 => (
            "#comment".to_owned(),
            String::new(),
            page.text_content(node),
        ),
        9 => ("#document".to_owned(), String::new(), String::new()),
        10 => ("html".to_owned(), String::new(), String::new()),
        11 => (
            "#document-fragment".to_owned(),
            String::new(),
            String::new(),
        ),
        _ => ("#unknown".to_owned(), String::new(), String::new()),
    }
}

fn element_identity(page: &WavePage, node: NodeId) -> (String, String, String) {
    let local = local_name_string(page, node);
    let is_html = page.namespace(node).is_some_and(|ns| ns.is_html());
    if is_html {
        return (
            local.to_ascii_uppercase(),
            local.to_ascii_lowercase(),
            String::new(),
        );
    }
    (local.clone(), local, String::new())
}

fn append_children(
    fields: &mut Vec<(&str, Json)>,
    page: &WavePage,
    children: Vec<NodeId>,
    depth: i64,
    pierce: bool,
) {
    if depth == 0 || children.is_empty() {
        return;
    }
    let child_depth = if depth < 0 { -1 } else { depth - 1 };
    let child_json = children
        .into_iter()
        .map(|child| serialize_node(page, child, child_depth, None, pierce))
        .collect();
    fields.push(("children", Json::Array(child_json)));
}

pub(super) fn cdp_page_set_document_content(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let html = require_str(params, "html")?;
    let url = engine.state.borrow().url.to_string();
    let _metrics = engine.load_page(&url, html, &[], true, true);
    Ok(json_obj(Vec::new()))
}

fn layout_viewport_json(page_x: f64, page_y: f64, width: f64, height: f64) -> Json {
    json_obj(vec![
        ("pageX", Json::Number(page_x)),
        ("pageY", Json::Number(page_y)),
        ("clientWidth", Json::Number(width)),
        ("clientHeight", Json::Number(height)),
    ])
}

fn visual_viewport_json(scroll_x: f64, scroll_y: f64, width: f64, height: f64) -> Json {
    json_obj(vec![
        ("offsetX", Json::Number(0.0)),
        ("offsetY", Json::Number(0.0)),
        ("pageX", Json::Number(scroll_x)),
        ("pageY", Json::Number(scroll_y)),
        ("clientWidth", Json::Number(width)),
        ("clientHeight", Json::Number(height)),
        ("scale", Json::Number(1.0)),
        ("zoom", Json::Number(1.0)),
    ])
}

fn content_size_json(width: f64, height: f64) -> Json {
    json_obj(vec![
        ("x", Json::Number(0.0)),
        ("y", Json::Number(0.0)),
        ("width", Json::Number(width)),
        ("height", Json::Number(height)),
    ])
}

pub(super) fn cdp_page_get_layout_metrics(engine: &mut crate::WaveWindEngine) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let scroll_x = state.scroll_x;
    let scroll_y = state.scroll_y;
    let page = &mut state.page;
    page.ensure_layout();
    let viewport = page.doc.viewport();
    let width = f64::from(viewport.width);
    let height = f64::from(viewport.height);
    let doc_el = page.document_element();
    let metrics = doc_el.and_then(|el| page.scroll_metrics(el));
    let (content_width, content_height) = match metrics {
        Some(m) => (
            f64::from(m.scroll_width.max(viewport.width)),
            f64::from(m.scroll_height.max(viewport.height)),
        ),
        None => (width, height),
    };
    let layout_viewport = layout_viewport_json(scroll_x, scroll_y, width, height);
    let visual_viewport = visual_viewport_json(scroll_x, scroll_y, width, height);
    let content_size = content_size_json(content_width, content_height);
    Ok(json_obj(vec![
        ("layoutViewport", layout_viewport.clone()),
        ("visualViewport", visual_viewport.clone()),
        ("contentSize", content_size.clone()),
        ("cssLayoutViewport", layout_viewport),
        ("cssVisualViewport", visual_viewport),
        ("cssContentSize", content_size),
    ]))
}

fn emulated_color_scheme(params: &Json) -> Option<bool> {
    let Some(Json::Array(features)) = params.get("features") else {
        return None;
    };
    for feature in features {
        let Some(name) = feature.get("name").and_then(Json::as_str) else {
            continue;
        };
        if !name.eq_ignore_ascii_case("prefers-color-scheme") {
            continue;
        }
        let value = feature.get("value").and_then(Json::as_str).unwrap_or("");
        return match value.to_ascii_lowercase().as_str() {
            "dark" => Some(true),
            "light" => Some(false),
            _ => None,
        };
    }
    None
}

pub(super) fn cdp_emulation_set_emulated_media(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let media = opt_str(params, "media").map(str::to_owned);
    let color_scheme = emulated_color_scheme(params);
    {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        if let Some(media) = media {
            page.doc.set_media_type(media.eq_ignore_ascii_case("print"));
            page.layout_dirty = true;
        }
        if let Some(dark) = color_scheme {
            page.doc.set_color_scheme(dark);
            page.layout_dirty = true;
        }
    }
    let mut host = crate::state::WaveWindHost::new(std::rc::Rc::clone(&engine.state));
    let _guard = crate::state::StateGuard::enter(&engine.state);
    crate::observers::flush_layout_observers(&mut engine.realm.vm, &mut host);
    let _ = crate::web_apis::drain_timers_and_microtasks(
        &mut engine.realm.vm,
        &mut host,
        256,
        false,
        0.0,
    );
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_emulation_set_device_metrics_override(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let width = opt_f64(params, "width")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: width"))?;
    let height = opt_f64(params, "height")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: height"))?;
    let scale = opt_f64(params, "deviceScaleFactor");
    {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        let current = page.doc.viewport();
        page.doc.set_viewport(Viewport {
            width: width.max(0.0) as f32,
            height: height.max(0.0) as f32,
            hidpi_scale: scale
                .map(|value| value.max(0.0) as f32)
                .unwrap_or(current.hidpi_scale),
        });
        page.layout_dirty = true;
    }
    let mut host = crate::state::WaveWindHost::new(std::rc::Rc::clone(&engine.state));
    let _guard = crate::state::StateGuard::enter(&engine.state);
    crate::observers::flush_layout_observers(&mut engine.realm.vm, &mut host);
    let _ = crate::web_apis::drain_timers_and_microtasks(
        &mut engine.realm.vm,
        &mut host,
        256,
        false,
        0.0,
    );
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_dom_get_document(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let depth = opt_i64(params, "depth").unwrap_or(1);
    let pierce = opt_bool(params, "pierce").unwrap_or(false);
    let state = engine.state.borrow();
    let root = state.page.document_root();
    let url = state.url.to_string();
    let node = serialize_node(&state.page, root, depth, Some(&url), pierce);
    Ok(json_obj(vec![("root", node)]))
}

pub(super) fn cdp_dom_query_selector(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let selector = require_str(params, "selector")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let scope = optional_scope_node(page, params)?;
    let found = page
        .query_selector(scope, selector)
        .map_err(|err| CdpError::new(-32000, err))?;
    let node_id = found.map(|node| node.raw()).unwrap_or(0);
    Ok(json_obj(vec![("nodeId", Json::Number(f64::from(node_id)))]))
}

pub(super) fn cdp_dom_query_selector_all(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let selector = require_str(params, "selector")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let scope = optional_scope_node(page, params)?;
    let nodes = page
        .query_selector_all(scope, selector)
        .map_err(|err| CdpError::new(-32000, err))?;
    let ids = nodes
        .into_iter()
        .map(|node| Json::Number(f64::from(node.raw())))
        .collect();
    Ok(json_obj(vec![("nodeIds", Json::Array(ids))]))
}

pub(super) fn cdp_dom_get_outer_html(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let state = engine.state.borrow();
    let page = &state.page;
    let html = page.outer_html(node);
    Ok(json_obj(vec![("outerHTML", Json::String(html))]))
}

pub(super) fn cdp_dom_get_attributes(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let state = engine.state.borrow();
    let page = &state.page;
    Ok(json_obj(vec![(
        "attributes",
        node_attributes_json(page, node),
    )]))
}

pub(super) fn cdp_dom_set_attribute_value(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let name = require_str(params, "name")?;
    let value = opt_str(params, "value").unwrap_or("");
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if page.local_name(node).is_none() {
        return Err(CdpError::new(-32000, "Node is not an Element"));
    }
    if !page.set_attribute(node, LocalName::from(name), value) {
        return Err(CdpError::new(-32000, "Failed to set attribute"));
    }
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_dom_remove_attribute(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let name = require_str(params, "name")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if page.local_name(node).is_none() {
        return Err(CdpError::new(-32000, "Node is not an Element"));
    }
    let _ = page.remove_attribute(node, &LocalName::from(name));
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_dom_remove_node(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if node == page.document_root() {
        return Err(CdpError::new(-32000, "Cannot remove document node"));
    }
    if let Some(parent) = page.parent_node(node) {
        let _ = page.remove_child(parent, node);
    }
    Ok(json_obj(Vec::new()))
}

fn rect_quad(rect: PhysicalRect) -> Json {
    let x = f64::from(rect.x);
    let y = f64::from(rect.y);
    let width = f64::from(rect.width);
    let height = f64::from(rect.height);
    Json::Array(vec![
        Json::Number(x),
        Json::Number(y),
        Json::Number(x + width),
        Json::Number(y),
        Json::Number(x + width),
        Json::Number(y + height),
        Json::Number(x),
        Json::Number(y + height),
    ])
}

pub(super) fn cdp_dom_get_box_model(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let rect = page.bounding_client_rect(node);
    let quad = rect_quad(rect);
    let model = json_obj(vec![
        ("content", quad.clone()),
        ("padding", quad.clone()),
        ("border", quad.clone()),
        ("margin", quad),
        ("width", Json::Number(f64::from(rect.width))),
        ("height", Json::Number(f64::from(rect.height))),
    ]);
    Ok(json_obj(vec![("model", model)]))
}

fn node_from_object_id(
    engine: &mut crate::WaveWindEngine,
    object_id: &str,
) -> Result<NodeId, CdpError> {
    let node = {
        let mut host = WaveWindHost::new(Rc::clone(&engine.state));
        let _guard = StateGuard::enter(&engine.state);
        let vm = &mut engine.realm.vm;
        let value = lookup_remote_object(vm, &mut host, object_id)
            .ok_or_else(|| CdpError::new(-32000, format!("No node with objectId {object_id}")))?;
        WaveWindState::unwrap_node(&*vm, value)
            .ok_or_else(|| CdpError::new(-32000, "Object is not a DOM node"))?
    };
    if engine.state.borrow().page.doc.links(node).is_none() {
        return Err(CdpError::new(-32000, "No node with given id found"));
    }
    Ok(node)
}

pub(super) fn resolve_target_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> Result<NodeId, CdpError> {
    if let Some(raw) = raw_node_id_param(params).filter(|raw| *raw != 0) {
        let state = engine.state.borrow();
        let node = NodeId::from_raw(raw).ok_or_else(|| CdpError::new(-32000, "Invalid nodeId"))?;
        if state.page.doc.links(node).is_none() {
            return Err(CdpError::new(-32000, "No node with given id found"));
        }
        return Ok(node);
    }
    let object_id = opt_str(params, "objectId")
        .ok_or_else(|| CdpError::new(-32602, "Missing nodeId, backendNodeId or objectId"))?;
    node_from_object_id(engine, object_id)
}

pub(super) fn cdp_dom_request_node(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let object_id = require_str(params, "objectId")?;
    let node = node_from_object_id(engine, object_id)?;
    Ok(json_obj(vec![(
        "nodeId",
        Json::Number(f64::from(node.raw())),
    )]))
}

fn element_at_point(page: &mut WavePage, x: f64, y: f64) -> NodeId {
    let mut current = page.element_from_point(x as f32, y as f32);
    while let Some(node) = current {
        if page.node_type(node) == 1 {
            return node;
        }
        current = page.parent_node(node);
    }
    page.body_element()
        .or_else(|| page.document_element())
        .unwrap_or_else(|| page.document_root())
}

pub(super) fn cdp_dom_get_node_for_location(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let x = opt_f64(params, "x")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: x"))?;
    let y = opt_f64(params, "y")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: y"))?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = element_at_point(page, x, y);
    let raw = f64::from(node.raw());
    Ok(json_obj(vec![
        ("nodeId", Json::Number(raw)),
        ("backendNodeId", Json::Number(raw)),
        ("frameId", Json::String("main".to_owned())),
    ]))
}

fn add_frame_id(node: Json) -> Json {
    match node {
        Json::Object(mut entries) => {
            if !entries.iter().any(|(key, _)| key == "frameId") {
                entries.push(("frameId".to_owned(), Json::String("main".to_owned())));
            }
            Json::Object(entries)
        }
        other => other,
    }
}

pub(super) fn cdp_dom_describe_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let depth = opt_i64(params, "depth").unwrap_or(0);
    let node = resolve_target_node(engine, params)?;
    let state = engine.state.borrow();
    let serialized = serialize_node(&state.page, node, depth, None, false);
    Ok(json_obj(vec![("node", add_frame_id(serialized))]))
}

pub(super) fn cdp_dom_resolve_node(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let value = engine
        .state
        .borrow_mut()
        .wrap_node(&mut engine.realm.vm, node);
    let object = format_remote_object(&mut engine.realm.vm, &mut host, value, false);
    Ok(json_obj(vec![("object", object)]))
}

pub(super) fn cdp_dom_get_content_quads(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let mut rects = page.client_rects(node);
    if rects.is_empty() {
        let rect = page.bounding_client_rect(node);
        if rect.width > 0.0 || rect.height > 0.0 {
            rects.push(rect);
        }
    }
    let quads = rects.into_iter().map(rect_quad).collect::<Vec<_>>();
    Ok(json_obj(vec![("quads", Json::Array(quads))]))
}

fn dispatch_focus_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    node: NodeId,
    event_type: &str,
    bubbles: bool,
) {
    let target_val = host.state.borrow_mut().wrap_node(vm, node);
    let event =
        crate::web_apis::create_event_obj(vm, host, "FocusEvent", event_type, bubbles, false);
    let _ =
        crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event);
}

pub(super) fn cdp_dom_focus(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let already = engine.state.borrow().page.doc.get_focussed_node_id() == Some(node);
    if !already {
        let changed = engine.state.borrow_mut().page.doc.set_focus_to(node);
        if changed {
            let vm = &mut engine.realm.vm;
            super::input::ensure_inline_handlers_for_event(vm, &mut host, node, "focus");
            super::input::ensure_inline_handlers_for_event(vm, &mut host, node, "focusin");
            dispatch_focus_event(vm, &mut host, node, "focus", false);
            dispatch_focus_event(vm, &mut host, node, "focusin", true);
        }
    }
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_dom_scroll_into_view_if_needed(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut state = engine.state.borrow_mut();
    let rect = state.page.bounding_client_rect(node);
    let scroll_y = state.scroll_y;
    let viewport_h = f64::from(state.page.doc.viewport().height);
    let top = f64::from(rect.y);
    let bottom = f64::from(rect.y + rect.height);
    let mut target = scroll_y;
    if top < scroll_y {
        target = top.max(0.0);
    } else if bottom > scroll_y + viewport_h {
        target = (bottom - viewport_h).max(0.0);
    }
    if (target - scroll_y).abs() > 0.01 {
        let scroll_x = state.scroll_x;
        state.scroll_y = target;
        state
            .page
            .layout
            .set_page_scroll(scroll_x as f32, target as f32);
        state.page.mark_mutated();
    }
    Ok(json_obj(Vec::new()))
}

fn computed_value_for_cv(cv: &style::properties::ComputedValues, prop: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    if let Some(longhand) = id.longhand_id() {
        return cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand));
    }
    match &id {
        PropertyId::Custom(name) => {
            cv.computed_value_to_string(PropertyDeclarationId::Custom(name))
        }
        _ => String::new(),
    }
}

fn computed_style_entry(cv: &style::properties::ComputedValues, prop: &str) -> Option<Json> {
    let value = computed_value_for_cv(cv, prop);
    if value.is_empty() {
        return None;
    }
    Some(json_obj(vec![
        ("name", Json::String(prop.to_owned())),
        ("value", Json::String(value)),
    ]))
}

pub(super) fn cdp_css_get_computed_style_for_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    page.doc.resolve_styles();
    let entries = page
        .doc
        .with_computed_style(node, |cv| {
            COMPUTED_STYLE_PROPS
                .iter()
                .filter_map(|&prop| computed_style_entry(cv, prop))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(json_obj(vec![("computedStyle", Json::Array(entries))]))
}

fn split_important(raw: &str) -> (String, bool) {
    let suffix_len = "!important".len();
    if raw.len() >= suffix_len
        && let Some((head, tail)) = raw.split_at_checked(raw.len() - suffix_len)
        && tail.eq_ignore_ascii_case("!important")
    {
        return (head.trim().to_owned(), true);
    }
    (raw.to_owned(), false)
}

fn parse_inline_declarations(css_text: &str) -> Vec<Json> {
    let mut properties = Vec::new();
    for decl in css_text.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_name, raw_value)) = trimmed.split_once(':') else {
            continue;
        };
        let name = raw_name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let (value, important) = split_important(raw_value.trim());
        properties.push(json_obj(vec![
            ("name", Json::String(name)),
            ("value", Json::String(value)),
            ("important", Json::Bool(important)),
            ("text", Json::String(trimmed.to_owned())),
        ]));
    }
    properties
}

pub(super) fn cdp_css_get_inline_styles_for_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let css_text = {
        let state = engine.state.borrow();
        state
            .page
            .get_attribute(node, &LocalName::from("style"))
            .map(|(_, value)| value.to_owned())
            .unwrap_or_default()
    };
    let properties = parse_inline_declarations(&css_text);
    let inline_style = json_obj(vec![
        ("cssText", Json::String(css_text)),
        ("cssProperties", Json::Array(properties)),
    ]);
    Ok(json_obj(vec![("inlineStyle", inline_style)]))
}

pub(super) fn cdp_node_ancestors(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let ids = node_id_list(params, "nodeIds");
    let state = engine.state.borrow();
    let page = &state.page;
    let mut seen = rustc_hash::FxHashSet::default();
    let mut ancestor_ids = Vec::new();
    for node in ids {
        let mut chain = Vec::new();
        let mut current = node;
        while let Some(parent) = page.parent_node(current) {
            if !seen.insert(parent) {
                break;
            }
            chain.push(parent);
            current = parent;
        }
        for id in chain.into_iter().rev() {
            ancestor_ids.push(Json::Number(f64::from(id.raw())));
        }
    }
    Ok(json_obj(vec![("ancestorIds", Json::Array(ancestor_ids))]))
}

fn child_list_json(page: &WavePage, node: NodeId, depth: i64) -> Option<Json> {
    page.doc.links(node)?;
    let nodes = if depth == 0 {
        Vec::new()
    } else {
        let child_depth = if depth < 0 { -1 } else { depth - 1 };
        page.child_nodes(node)
            .into_iter()
            .map(|child| serialize_node(page, child, child_depth, None, false))
            .collect()
    };
    Some(json_obj(vec![
        ("parentId", Json::Number(f64::from(node.raw()))),
        ("nodes", Json::Array(nodes)),
    ]))
}

pub(super) fn cdp_child_node_lists(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let ids = node_id_list(params, "nodeIds");
    let depth = opt_i64(params, "depth").unwrap_or(-1);
    let state = engine.state.borrow();
    let page = &state.page;
    let lists = ids
        .into_iter()
        .filter_map(|node| child_list_json(page, node, depth))
        .collect();
    Ok(json_obj(vec![("lists", Json::Array(lists))]))
}
