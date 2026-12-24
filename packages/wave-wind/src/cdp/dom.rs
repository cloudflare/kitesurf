// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM, runtime, page and CSS CDP handlers.

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::{NodeId, Viewport};
use wave_layout::geometry::PhysicalRect;

use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WaveNode, WavePage};

use super::dispatch::{
    opt_bool, opt_f64, opt_i64, opt_str, optional_scope_node, require_node, require_str,
};
use super::json::{CdpError, CdpResult, Json, json_obj, json_quote, parse_json};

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

fn serialize_node(page: &WavePage, node: NodeId, depth: i64, document_url: Option<&str>) -> Json {
    let node_type = page.node_type(node);
    let children = page.child_nodes(node);
    let raw = f64::from(node.raw());
    let (node_name, local_name, node_value) = node_identity(page, node, node_type);
    let mut fields = vec![
        ("nodeId", Json::Number(raw)),
        ("backendNodeId", Json::Number(raw)),
        ("nodeType", Json::Number(f64::from(node_type))),
        ("nodeName", Json::String(node_name)),
        ("localName", Json::String(local_name)),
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
    fields.push(("childNodeCount", Json::Number(children.len() as f64)));
    append_children(&mut fields, page, children, depth);
    json_obj(fields)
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

fn append_children<'a>(
    fields: &mut Vec<(&'a str, Json)>,
    page: &WavePage,
    children: Vec<NodeId>,
    depth: i64,
) {
    if depth == 0 || children.is_empty() {
        return;
    }
    let child_depth = if depth < 0 { -1 } else { depth - 1 };
    let child_json = children
        .into_iter()
        .map(|child| serialize_node(page, child, child_depth, None))
        .collect();
    fields.push(("children", Json::Array(child_json)));
}

pub(super) fn cdp_runtime_evaluate(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let expression = require_str(params, "expression")?;
    let _return_by_value = opt_bool(params, "returnByValue").unwrap_or(false);
    let template = concat!(
        "(function(){var __ks_v;try{__ks_v=(0,eval)(__KS_EXPR__);}",
        "catch(__ks_e){return JSON.stringify({__ks_error:String((__ks_e&&__ks_e.stack)||__ks_e)});}",
        "var __ks_t=typeof __ks_v;",
        "if(__ks_t===\"undefined\")return JSON.stringify({t:\"undefined\"});",
        "if(__ks_v===null)return JSON.stringify({t:\"object\",j:\"null\",subtype:\"null\"});",
        "if(__ks_t===\"number\"){",
        "if(__ks_v!==__ks_v)return JSON.stringify({t:\"number\",s:\"NaN\"});",
        "if(__ks_v===Infinity)return JSON.stringify({t:\"number\",s:\"Infinity\"});",
        "if(__ks_v===-Infinity)return JSON.stringify({t:\"number\",s:\"-Infinity\"});",
        "}",
        "try{var __ks_j=JSON.stringify(__ks_v);",
        "if(__ks_j!==undefined)return JSON.stringify({t:__ks_t,j:__ks_j});",
        "}catch(__ks_e2){}",
        "return JSON.stringify({t:__ks_t,s:String(__ks_v)});})()"
    );
    let script = template.replace("__KS_EXPR__", &json_quote(expression));
    match engine.eval_js(&script) {
        Err(err) => Ok(exception_details_response(&err, None)),
        Ok(out) => evaluate_output_response(&out),
    }
}

fn exception_details_response(text: &str, exception: Option<Json>) -> Json {
    let mut details = vec![("text", Json::String(text.to_owned()))];
    if let Some(exception) = exception {
        details.push(("exception", exception));
    }
    json_obj(vec![("exceptionDetails", json_obj(details))])
}

fn evaluate_output_response(out: &str) -> CdpResult {
    let Ok(envelope) = parse_json(out) else {
        let text = format!("Invalid evaluation result: {out}");
        return Ok(exception_details_response(&text, None));
    };
    if let Some(err) = envelope.get("__ks_error").and_then(Json::as_str) {
        let exception = json_obj(vec![
            ("type", Json::String("object".to_owned())),
            ("subtype", Json::String("error".to_owned())),
            ("description", Json::String(err.to_owned())),
        ]);
        return Ok(exception_details_response(err, Some(exception)));
    }
    let value_type = envelope
        .get("t")
        .and_then(Json::as_str)
        .unwrap_or("undefined");
    let remote = build_remote_object(&envelope, value_type);
    Ok(json_obj(vec![("result", remote)]))
}

fn build_remote_object(envelope: &Json, value_type: &str) -> Json {
    if value_type == "undefined" {
        return json_obj(vec![("type", Json::String("undefined".to_owned()))]);
    }
    if envelope.get("subtype").and_then(Json::as_str) == Some("null") {
        return json_obj(vec![
            ("type", Json::String("object".to_owned())),
            ("subtype", Json::String("null".to_owned())),
            ("value", Json::Null),
        ]);
    }
    if let Some(json_text) = envelope.get("j").and_then(Json::as_str) {
        return remote_json_value(value_type, json_text);
    }
    if let Some(text) = envelope.get("s").and_then(Json::as_str) {
        return remote_serialized_value(value_type, text);
    }
    json_obj(vec![("type", Json::String(value_type.to_owned()))])
}

fn remote_json_value(value_type: &str, json_text: &str) -> Json {
    let parsed = parse_json(json_text).unwrap_or_else(|_| Json::String(json_text.to_owned()));
    let mut fields = vec![("type", Json::String(value_type.to_owned()))];
    if value_type == "object" && matches!(&parsed, Json::Null) {
        fields.push(("subtype", Json::String("null".to_owned())));
    }
    fields.push(("value", parsed));
    json_obj(fields)
}

fn remote_serialized_value(value_type: &str, text: &str) -> Json {
    if value_type == "number" {
        return json_obj(vec![
            ("type", Json::String("number".to_owned())),
            ("unserializableValue", Json::String(text.to_owned())),
            ("description", Json::String(text.to_owned())),
        ]);
    }
    if value_type == "function" || value_type == "object" {
        return json_obj(vec![
            ("type", Json::String(value_type.to_owned())),
            ("description", Json::String(text.to_owned())),
        ]);
    }
    json_obj(vec![
        ("type", Json::String(value_type.to_owned())),
        ("value", Json::String(text.to_owned())),
    ])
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

pub(super) fn cdp_page_get_frame_tree(engine: &crate::WaveWindEngine) -> CdpResult {
    let url = engine.state.borrow().url.to_string();
    let frame = json_obj(vec![
        ("id", Json::String("main".to_owned())),
        ("url", Json::String(url)),
        ("mimeType", Json::String("text/html".to_owned())),
    ]);
    Ok(json_obj(vec![(
        "frameTree",
        json_obj(vec![("frame", frame)]),
    )]))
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
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_dom_get_document(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let depth = opt_i64(params, "depth").unwrap_or(1);
    let state = engine.state.borrow();
    let root = state.page.document_root();
    let url = state.url.to_string();
    let node = serialize_node(&state.page, root, depth, Some(&url));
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
    let state = engine.state.borrow();
    let page = &state.page;
    let node = require_node(page, params)?;
    let html = page.outer_html(node);
    Ok(json_obj(vec![("outerHTML", Json::String(html))]))
}

pub(super) fn cdp_dom_get_attributes(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let state = engine.state.borrow();
    let page = &state.page;
    let node = require_node(page, params)?;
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
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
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
