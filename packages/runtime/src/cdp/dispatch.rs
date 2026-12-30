// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CDP method router and request-parameter helpers.

use wave_dom::NodeId;

use crate::traits::{WaveDocument, WavePage};

use super::accessibility::cdp_accessibility_tree;
use super::css_query::{
    cdp_enumerate_style_sheets, cdp_form_state_snapshot, cdp_get_ancestor_element_ids,
    cdp_match_selector_list, cdp_not_rendered_node_ids, cdp_parse_style_sheet,
    cdp_set_control_value_as_user,
};
use super::dom::{
    cdp_child_node_lists, cdp_css_get_computed_style_for_node, cdp_css_get_inline_styles_for_node,
    cdp_dom_describe_node, cdp_dom_focus, cdp_dom_get_attributes, cdp_dom_get_box_model,
    cdp_dom_get_content_quads, cdp_dom_get_document, cdp_dom_get_node_for_location,
    cdp_dom_get_outer_html, cdp_dom_query_selector, cdp_dom_query_selector_all,
    cdp_dom_remove_attribute, cdp_dom_remove_node, cdp_dom_request_node, cdp_dom_resolve_node,
    cdp_dom_scroll_into_view_if_needed, cdp_dom_set_attribute_value,
    cdp_emulation_set_device_metrics_override, cdp_emulation_set_emulated_media,
    cdp_node_ancestors, cdp_page_get_layout_metrics, cdp_page_set_document_content,
};
use super::frames::{
    cdp_call_function_on_in_frame, cdp_evaluate_in_frame, cdp_install_iframe_content,
    cdp_page_get_frame_tree,
};
use super::input::{cdp_input_dispatch_key_event, cdp_input_dispatch_mouse_event, input_insert_text};
use super::json::{CdpError, Json, error_response, ok_response, parse_json};
use super::runtime::{
    cdp_runtime_call_function_on, cdp_runtime_evaluate, cdp_runtime_get_properties,
    cdp_runtime_release_object,
};
use super::{diagnostics, mutations, paint, pdf};

/// Dispatches one CDP method call and returns a JSON envelope (`result` or `error`).
pub fn dispatch_cdp(engine: &mut crate::WaveWindEngine, method: &str, params_json: &str) -> String {
    let trimmed = params_json.trim();
    let params = if trimmed.is_empty() {
        Json::Object(Vec::new())
    } else {
        match parse_json(trimmed) {
            Ok(value) => value,
            Err(err) => return error_response(-32700, &format!("Parse error: {err}")),
        }
    };
    if !matches!(&params, Json::Object(_)) {
        return error_response(-32602, "Invalid params: expected object");
    }
    let result = dispatch_runtime(engine, method, &params)
        .or_else(|| dispatch_page_emulation(engine, method, &params))
        .or_else(|| dispatch_dom(engine, method, &params))
        .or_else(|| dispatch_input(engine, method, &params))
        .or_else(|| dispatch_ks_bridge(engine, method, &params));
    let Some(result) = result else {
        return error_response(-32601, &format!("Method not found: {method}"));
    };
    match result {
        Ok(value) => ok_response(value),
        Err(err) => error_response(err.code, &err.message),
    }
}

#[inline(never)]
fn dispatch_runtime(
    engine: &mut crate::WaveWindEngine,
    method: &str,
    params: &Json,
) -> Option<Result<Json, CdpError>> {
    Some(match method {
        "Runtime.evaluate" => dispatch_runtime_evaluate(engine, params),
        "Runtime.callFunctionOn" => dispatch_runtime_call_function_on(engine, params),
        "Runtime.releaseObject" => cdp_runtime_release_object(engine, params),
        "Runtime.getProperties" => cdp_runtime_get_properties(engine, params),
        _ => return None,
    })
}

#[inline(never)]
fn dispatch_page_emulation(
    engine: &mut crate::WaveWindEngine,
    method: &str,
    params: &Json,
) -> Option<Result<Json, CdpError>> {
    Some(match method {
        "Page.setDocumentContent" => cdp_page_set_document_content(engine, params),
        "Page.getFrameTree" => cdp_page_get_frame_tree(engine, params),
        "Page.getLayoutMetrics" => cdp_page_get_layout_metrics(engine),
        "Emulation.setDeviceMetricsOverride" => {
            cdp_emulation_set_device_metrics_override(engine, params)
        }
        "Emulation.setEmulatedMedia" => cdp_emulation_set_emulated_media(engine, params),
        _ => return None,
    })
}

#[inline(never)]
fn dispatch_dom(
    engine: &mut crate::WaveWindEngine,
    method: &str,
    params: &Json,
) -> Option<Result<Json, CdpError>> {
    Some(match method {
        "DOM.getDocument" => cdp_dom_get_document(engine, params),
        "DOM.describeNode" => cdp_dom_describe_node(engine, params),
        "DOM.resolveNode" => cdp_dom_resolve_node(engine, params),
        "DOM.requestNode" => cdp_dom_request_node(engine, params),
        "DOM.getNodeForLocation" => cdp_dom_get_node_for_location(engine, params),
        "DOM.getContentQuads" => cdp_dom_get_content_quads(engine, params),
        "DOM.focus" => cdp_dom_focus(engine, params),
        "DOM.scrollIntoViewIfNeeded" => cdp_dom_scroll_into_view_if_needed(engine, params),
        "DOM.querySelector" => cdp_dom_query_selector(engine, params),
        "DOM.querySelectorAll" => cdp_dom_query_selector_all(engine, params),
        "DOM.getOuterHTML" => cdp_dom_get_outer_html(engine, params),
        "DOM.getAttributes" => cdp_dom_get_attributes(engine, params),
        "DOM.setAttributeValue" => cdp_dom_set_attribute_value(engine, params),
        "DOM.removeAttribute" => cdp_dom_remove_attribute(engine, params),
        "DOM.removeNode" => cdp_dom_remove_node(engine, params),
        "DOM.getBoxModel" => cdp_dom_get_box_model(engine, params),
        "CSS.getComputedStyleForNode" => cdp_css_get_computed_style_for_node(engine, params),
        "CSS.getInlineStylesForNode" => cdp_css_get_inline_styles_for_node(engine, params),
        _ => return None,
    })
}

#[inline(never)]
fn dispatch_input(
    engine: &mut crate::WaveWindEngine,
    method: &str,
    params: &Json,
) -> Option<Result<Json, CdpError>> {
    Some(match method {
        "Input.dispatchMouseEvent" => cdp_input_dispatch_mouse_event(engine, params),
        "Input.dispatchKeyEvent" => cdp_input_dispatch_key_event(engine, params),
        "Input.insertText" => input_insert_text(engine, params),
        _ => return None,
    })
}

#[inline(never)]
fn dispatch_ks_bridge(
    engine: &mut crate::WaveWindEngine,
    method: &str,
    params: &Json,
) -> Option<Result<Json, CdpError>> {
    Some(match method {
        "__ks.nodeAncestors" => cdp_node_ancestors(engine, params),
        "__ks.childNodeLists" => cdp_child_node_lists(engine, params),
        "__ks.getAncestorElementIds" => cdp_get_ancestor_element_ids(engine, params),
        "__ks.matchSelectorList" => cdp_match_selector_list(engine, params),
        "__ks.enumerateStyleSheets" => cdp_enumerate_style_sheets(engine, params),
        "__ks.parseStyleSheet" => cdp_parse_style_sheet(engine, params),
        "__ks.notRenderedNodeIds" => cdp_not_rendered_node_ids(engine, params),
        "__ks.formStateSnapshot" => cdp_form_state_snapshot(engine, params),
        "__ks.setControlValueAsUser" => cdp_set_control_value_as_user(engine, params),
        "__ks.accessibilityTree" => cdp_accessibility_tree(engine, params),
        "__ks.installIframeContent" => cdp_install_iframe_content(engine, params),
        "__ks.evaluateInFrame" => cdp_evaluate_in_frame(engine, params),
        "__ks.recordScene" => paint::cdp_record_scene(engine, params),
        "__ks.getPaintResources" => paint::cdp_get_paint_resources(engine, params),
        "__ks.getFontUrlData" => paint::cdp_get_font_url_data(engine, params),
        "__ks.refetchImage" => paint::cdp_refetch_image(engine, params),
        "__ks.recordPdfScenes" => pdf::cdp_record_pdf_scenes(engine, params),
        "__ks.pageBoxJson" => pdf::cdp_page_box_json(engine, params),
        "__ks.boaForceCollect" => diagnostics::cdp_boa_force_collect(engine, params),
        "__ks.fontFamilies" => diagnostics::cdp_font_families(engine, params),
        "__ks.setSuppressBackgrounds" => paint::cdp_set_suppress_backgrounds(engine, params),
        "__ks.setCdpDomActive" => mutations::cdp_set_cdp_dom_active(engine, params),
        "__ks.drainMutations" => mutations::cdp_drain_mutations(engine, params),
        "__ks.deliverWorkerEvent" => super::host_bridge::cdp_deliver_worker_event(engine, params),
        "__ks.deliverXhr" => super::host_bridge::cdp_deliver_xhr(engine, params),
        "__ks.deliverScriptLoad" => super::host_bridge::cdp_deliver_script_load(engine, params),
        "__ks.deliverStyleLoad" => super::host_bridge::cdp_deliver_style_load(engine, params),
        "__ks.deliverImageLoad" => super::host_bridge::cdp_deliver_image_load(engine, params),
        "__ks.seedRuntime"
        | "__ks.enableAsyncFetch"
        | "__ks.deliverFetch"
        | "__ks.deliverCryptoResult"
        | "__ks.deliverWsEvent"
        | "__ks.drainHostEvents"
        | "__ks.pumpTimers"
        | "__ks.syncCookies"
        | "__ks.webStorage"
        | "__ks.installBindings"
        | "__ks.setInitScripts"
        | "__ks.traverseHistory"
        | "__ks.setHistoryLength" => {
            super::host_bridge::dispatch_host_bridge(engine, method, params)
        }
        _ => return None,
    })
}

fn frame_id_param(params: &Json) -> Option<&str> {
    opt_str(params, "frameId").filter(|frame_id| !frame_id.is_empty() && *frame_id != "main")
}

#[inline(never)]
fn dispatch_runtime_evaluate(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> Result<Json, CdpError> {
    if frame_id_param(params).is_some() {
        return cdp_evaluate_in_frame(engine, params);
    }
    cdp_runtime_evaluate(engine, params)
}

#[inline(never)]
fn dispatch_runtime_call_function_on(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> Result<Json, CdpError> {
    if frame_id_param(params).is_some() {
        return cdp_call_function_on_in_frame(engine, params);
    }
    cdp_runtime_call_function_on(engine, params)
}

pub(super) fn require_str<'a>(params: &'a Json, key: &str) -> Result<&'a str, CdpError> {
    params
        .get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| CdpError::new(-32602, format!("Missing or invalid parameter: {key}")))
}

pub(super) fn opt_str<'a>(params: &'a Json, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Json::as_str)
}

pub(super) fn opt_f64(params: &Json, key: &str) -> Option<f64> {
    params.get(key).and_then(Json::as_f64)
}

pub(super) fn opt_i64(params: &Json, key: &str) -> Option<i64> {
    params.get(key).and_then(Json::as_i64)
}

pub(super) fn opt_bool(params: &Json, key: &str) -> Option<bool> {
    params.get(key).and_then(Json::as_bool)
}

pub(super) fn node_id_list(params: &Json, key: &str) -> Vec<NodeId> {
    let Some(Json::Array(items)) = params.get(key) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Json::as_u32)
        .filter_map(NodeId::from_raw)
        .collect()
}

pub(super) fn raw_node_id_param(params: &Json) -> Option<u32> {
    params
        .get("nodeId")
        .and_then(Json::as_u32)
        .or_else(|| params.get("backendNodeId").and_then(Json::as_u32))
}

pub(super) fn require_node(page: &WavePage, params: &Json) -> Result<NodeId, CdpError> {
    let raw = raw_node_id_param(params)
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: nodeId"))?;
    let node = NodeId::from_raw(raw).ok_or_else(|| CdpError::new(-32000, "Invalid nodeId"))?;
    if page.doc.links(node).is_none() {
        return Err(CdpError::new(-32000, "No node with given id found"));
    }
    Ok(node)
}

pub(super) fn optional_scope_node(page: &WavePage, params: &Json) -> Result<NodeId, CdpError> {
    let Some(raw) = raw_node_id_param(params) else {
        return Ok(page.document_root());
    };
    if raw == 0 {
        return Ok(page.document_root());
    }
    let node = NodeId::from_raw(raw).ok_or_else(|| CdpError::new(-32000, "Invalid nodeId"))?;
    if page.doc.links(node).is_none() {
        return Err(CdpError::new(-32000, "No node with given id found"));
    }
    Ok(node)
}
