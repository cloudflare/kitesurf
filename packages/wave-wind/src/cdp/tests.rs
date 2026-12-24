// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CDP handler unit tests.

use super::dispatch_cdp;
use super::json::{Json, json_obj, json_quote, parse_json};
use crate::WaveWindEngine;

fn call(engine: &mut WaveWindEngine, method: &str, params: &str) -> Json {
    let response = dispatch_cdp(engine, method, params);
    parse_json(&response).expect("valid response JSON")
}

fn result_of(response: &Json) -> &Json {
    response.get("result").expect("result envelope")
}

fn find_node<'a>(node: &'a Json, predicate: &impl Fn(&Json) -> bool) -> Option<&'a Json> {
    if predicate(node) {
        return Some(node);
    }
    if let Some(Json::Array(children)) = node.get("children") {
        for child in children {
            if let Some(found) = find_node(child, predicate) {
                return Some(found);
            }
        }
    }
    None
}

fn node_str<'a>(node: &'a Json, key: &str) -> &'a str {
    node.get(key).and_then(Json::as_str).unwrap_or("")
}

fn node_num(node: &Json, key: &str) -> f64 {
    node.get(key).and_then(Json::as_f64).unwrap_or(f64::NAN)
}

#[test]
fn json_parser_and_serializer_roundtrip() {
    let value =
        parse_json(r#"{"a":1,"b":"x\n","c":[true,null,2.5],"d":{"e":-3}}"#).expect("parse object");
    assert_eq!(value.get("a").and_then(Json::as_f64), Some(1.0));
    assert_eq!(value.get("b").and_then(Json::as_str), Some("x\n"));
    match value.get("c") {
        Some(Json::Array(items)) => {
            assert_eq!(items.len(), 3);
            assert_eq!(items[0], Json::Bool(true));
            assert_eq!(items[1], Json::Null);
            assert_eq!(items[2], Json::Number(2.5));
        }
        other => panic!("unexpected c value: {other:?}"),
    }
    assert_eq!(
        value
            .get("d")
            .and_then(|item| item.get("e"))
            .and_then(Json::as_f64),
        Some(-3.0)
    );
    let escaped = json_quote("a\"b\\c\n");
    assert_eq!(
        parse_json(&escaped).expect("parse escaped string"),
        Json::String("a\"b\\c\n".to_owned())
    );
    assert!(parse_json("{bad").is_err());
    assert!(parse_json("").is_err());
}

#[test]
fn runtime_evaluate_reports_typed_values_and_exceptions() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"1 + 2","returnByValue":true}"#,
    );
    let remote = result_of(&response).get("result").expect("remote object");
    assert_eq!(node_str(remote, "type"), "number");
    assert_eq!(remote.get("value").and_then(Json::as_f64), Some(3.0));

    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"'a' + 'b'","returnByValue":true}"#,
    );
    let remote = result_of(&response).get("result").expect("remote object");
    assert_eq!(node_str(remote, "type"), "string");
    assert_eq!(node_str(remote, "value"), "ab");

    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"({x: 7, y: [1, 2]})","returnByValue":true}"#,
    );
    let remote = result_of(&response).get("result").expect("remote object");
    assert_eq!(node_str(remote, "type"), "object");
    assert_eq!(
        remote
            .get("value")
            .and_then(|value| value.get("x"))
            .and_then(Json::as_f64),
        Some(7.0)
    );

    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"throw new Error('boom')"}"#,
    );
    let text = result_of(&response)
        .get("exceptionDetails")
        .and_then(|details| details.get("text"))
        .and_then(Json::as_str)
        .unwrap_or("");
    assert!(text.contains("boom"), "exception text: {text}");
}

#[test]
fn dom_get_document_query_and_outer_html() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><head><title>t</title></head><body><div id=\"app\" class=\"box\"><p id=\"p\">hello</p></div></body></html>";
    let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
    let response = call(&mut engine, "Page.setDocumentContent", &params);
    assert!(response.get("error").is_none(), "setDocumentContent failed");

    let response = call(
        &mut engine,
        "DOM.getDocument",
        r#"{"depth":-1,"pierce":false}"#,
    );
    let root = result_of(&response).get("root").expect("root node");
    assert_eq!(node_num(root, "nodeType"), 9.0);
    assert_eq!(node_str(root, "nodeName"), "#document");
    let div = find_node(root, &|node| node_str(node, "localName") == "div").expect("div node");
    assert_eq!(node_str(div, "nodeName"), "DIV");
    let attrs = match div.get("attributes") {
        Some(Json::Array(items)) => items
            .iter()
            .filter_map(Json::as_str)
            .collect::<Vec<_>>()
            .join(","),
        _ => String::new(),
    };
    assert!(attrs.contains("id,app"), "attrs: {attrs}");
    assert!(attrs.contains("class,box"), "attrs: {attrs}");

    let root_id = node_num(root, "nodeId");
    let query_params = json_obj(vec![
        ("nodeId", Json::Number(root_id)),
        ("selector", Json::String("#p".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "DOM.querySelector", &query_params);
    let p_id = result_of(&response)
        .get("nodeId")
        .and_then(Json::as_f64)
        .expect("querySelector nodeId");
    assert!(p_id > 0.0);

    let outer_params = json_obj(vec![("nodeId", Json::Number(p_id))]).to_json_string();
    let response = call(&mut engine, "DOM.getOuterHTML", &outer_params);
    let outer = result_of(&response)
        .get("outerHTML")
        .and_then(Json::as_str)
        .unwrap_or("");
    assert!(outer.contains("<p"), "outerHTML: {outer}");
    assert!(outer.contains("hello"), "outerHTML: {outer}");

    let all_params = json_obj(vec![
        ("nodeId", Json::Number(root_id)),
        ("selector", Json::String("div, p".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "DOM.querySelectorAll", &all_params);
    let count = match result_of(&response).get("nodeIds") {
        Some(Json::Array(items)) => items.len(),
        _ => 0,
    };
    assert!(count >= 2, "querySelectorAll count: {count}");
}

#[test]
fn emulation_set_device_metrics_updates_viewport() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let response = call(
        &mut engine,
        "Emulation.setDeviceMetricsOverride",
        r#"{"width":1024,"height":768,"deviceScaleFactor":1,"mobile":false}"#,
    );
    assert!(response.get("error").is_none());
    let (width, height) = {
        let state = engine.state.borrow();
        let viewport = state.page.doc.viewport();
        (viewport.width, viewport.height)
    };
    assert_eq!(width, 1024.0);
    assert_eq!(height, 768.0);
    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"window.innerWidth + 'x' + window.innerHeight","returnByValue":true}"#,
    );
    let remote = result_of(&response).get("result").expect("remote object");
    assert_eq!(node_str(remote, "value"), "1024x768");
}

#[test]
fn runtime_handles_call_function_and_dom_interop() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body><div id=\"app\"><p id=\"p\" style=\"display:block;width:120px;height:20px\">hello</p></div></body></html>";
    let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
    let response = call(&mut engine, "Page.setDocumentContent", &params);
    assert!(response.get("error").is_none(), "setDocumentContent failed");

    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"document.getElementById('p')","returnByValue":false}"#,
    );
    let remote = result_of(&response).get("result").expect("remote object");
    assert_eq!(node_str(remote, "type"), "object");
    assert_eq!(node_str(remote, "subtype"), "node");
    let node_object_id = node_str(remote, "objectId").to_owned();
    assert!(
        node_object_id.starts_with("obj:"),
        "objectId: {node_object_id}"
    );

    let call_params = json_obj(vec![
        ("objectId", Json::String(node_object_id.clone())),
        (
            "functionDeclaration",
            Json::String("function(){ return this.id; }".to_owned()),
        ),
        ("returnByValue", Json::Bool(true)),
    ])
    .to_json_string();
    let response = call(&mut engine, "Runtime.callFunctionOn", &call_params);
    let remote = result_of(&response).get("result").expect("call result");
    assert_eq!(node_str(remote, "type"), "string");
    assert_eq!(node_str(remote, "value"), "p");

    let call_params = json_obj(vec![
        ("objectId", Json::String(node_object_id.clone())),
        (
            "functionDeclaration",
            Json::String("function(){ return {tag: this.tagName, count: 2}; }".to_owned()),
        ),
        ("returnByValue", Json::Bool(false)),
    ])
    .to_json_string();
    let response = call(&mut engine, "Runtime.callFunctionOn", &call_params);
    let remote = result_of(&response).get("result").expect("call result");
    let result_object_id = node_str(remote, "objectId").to_owned();
    assert!(result_object_id.starts_with("obj:"));
    let props_params = json_obj(vec![
        ("objectId", Json::String(result_object_id)),
        ("ownProperties", Json::Bool(true)),
    ])
    .to_json_string();
    let response = call(&mut engine, "Runtime.getProperties", &props_params);
    let props = result_of(&response).get("result").expect("properties");
    let prop_count = match props {
        Json::Array(items) => items.len(),
        _ => 0,
    };
    assert_eq!(prop_count, 2, "properties: {props:?}");

    let describe_params = json_obj(vec![
        ("objectId", Json::String(node_object_id.clone())),
        ("depth", Json::Number(0.0)),
    ])
    .to_json_string();
    let response = call(&mut engine, "DOM.describeNode", &describe_params);
    let node = result_of(&response).get("node").expect("node");
    assert_eq!(node_str(node, "localName"), "p");
    assert_eq!(node_str(node, "frameId"), "main");
    let backend_id = node_num(node, "backendNodeId");

    let resolve_params =
        json_obj(vec![("backendNodeId", Json::Number(backend_id))]).to_json_string();
    let response = call(&mut engine, "DOM.resolveNode", &resolve_params);
    let resolved = result_of(&response).get("object").expect("resolved object");
    let resolved_id = node_str(resolved, "objectId").to_owned();
    assert!(resolved_id.starts_with("obj:"));

    let quads_params =
        json_obj(vec![("objectId", Json::String(node_object_id.clone()))]).to_json_string();
    let response = call(&mut engine, "DOM.getContentQuads", &quads_params);
    let quads = match result_of(&response).get("quads") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("unexpected quads: {other:?}"),
    };
    assert!(!quads.is_empty(), "quads should not be empty");
    match &quads[0] {
        Json::Array(points) => assert_eq!(points.len(), 8),
        other => panic!("unexpected quad: {other:?}"),
    }

    let box_params =
        json_obj(vec![("objectId", Json::String(node_object_id.clone()))]).to_json_string();
    let response = call(&mut engine, "DOM.getBoxModel", &box_params);
    assert!(result_of(&response).get("model").is_some());

    let focus_params =
        json_obj(vec![("objectId", Json::String(node_object_id.clone()))]).to_json_string();
    let response = call(&mut engine, "DOM.focus", &focus_params);
    assert!(response.get("error").is_none());

    let scroll_params =
        json_obj(vec![("objectId", Json::String(node_object_id.clone()))]).to_json_string();
    let response = call(&mut engine, "DOM.scrollIntoViewIfNeeded", &scroll_params);
    assert!(response.get("error").is_none());

    let release_params =
        json_obj(vec![("objectId", Json::String(node_object_id))]).to_json_string();
    let response = call(&mut engine, "Runtime.releaseObject", &release_params);
    assert!(response.get("error").is_none());
    let response = call(&mut engine, "DOM.describeNode", &describe_params);
    assert!(
        response.get("error").is_some(),
        "released handle should fail"
    );
}
