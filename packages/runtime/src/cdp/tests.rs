// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CDP handler unit tests.

use super::dispatch_cdp;
use super::host_bridge::base64_encode;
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

#[test]
fn page_get_layout_metrics_reports_viewport_and_content() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body style=\"margin:0\"><div style=\"height:1200px;width:100px\">tall</div></body></html>";
    let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
    let response = call(&mut engine, "Page.setDocumentContent", &params);
    assert!(response.get("error").is_none(), "setDocumentContent failed");

    let response = call(&mut engine, "Page.getLayoutMetrics", "{}");
    let result = result_of(&response);
    let layout = result.get("layoutViewport").expect("layoutViewport");
    assert_eq!(node_num(layout, "clientWidth"), 800.0);
    assert_eq!(node_num(layout, "clientHeight"), 600.0);
    let visual = result.get("visualViewport").expect("visualViewport");
    assert_eq!(node_num(visual, "scale"), 1.0);
    assert_eq!(node_num(visual, "zoom"), 1.0);
    let content = result.get("contentSize").expect("contentSize");
    assert!(node_num(content, "width") >= 800.0);
    assert!(node_num(content, "height") >= 600.0);
    assert!(result.get("cssLayoutViewport").is_some());
    assert!(result.get("cssVisualViewport").is_some());
    assert!(result.get("cssContentSize").is_some());
}

#[test]
fn dom_get_node_for_location_hit_tests_layout() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body style=\"margin:0\"><div id=\"hit\" style=\"position:absolute;left:0;top:0;width:200px;height:200px\">x</div></body></html>";
    let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
    let response = call(&mut engine, "Page.setDocumentContent", &params);
    assert!(response.get("error").is_none(), "setDocumentContent failed");

    let response = call(&mut engine, "DOM.getNodeForLocation", r#"{"x":50,"y":50}"#);
    let result = result_of(&response);
    let node_id = node_num(result, "nodeId");
    assert!(node_id > 0.0);
    assert_eq!(node_num(result, "backendNodeId"), node_id);
    assert_eq!(node_str(result, "frameId"), "main");

    let response = call(&mut engine, "DOM.getDocument", r#"{"depth":0}"#);
    let root = result_of(&response).get("root").expect("root node");
    let root_id = node_num(root, "nodeId");
    let query_params = json_obj(vec![
        ("nodeId", Json::Number(root_id)),
        ("selector", Json::String("#hit".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "DOM.querySelector", &query_params);
    let hit_id = result_of(&response)
        .get("nodeId")
        .and_then(Json::as_f64)
        .expect("hit nodeId");
    assert_eq!(node_id, hit_id);
}

#[test]
fn dom_request_node_and_inline_styles() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body><p id=\"p\" style=\"color: red; display: block !important\">hi</p></body></html>";
    let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
    let response = call(&mut engine, "Page.setDocumentContent", &params);
    assert!(response.get("error").is_none(), "setDocumentContent failed");

    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"document.getElementById('p')"}"#,
    );
    let remote = result_of(&response).get("result").expect("remote object");
    let object_id = node_str(remote, "objectId").to_owned();
    let request_params = json_obj(vec![("objectId", Json::String(object_id))]).to_json_string();
    let response = call(&mut engine, "DOM.requestNode", &request_params);
    let node_id = result_of(&response)
        .get("nodeId")
        .and_then(Json::as_f64)
        .expect("requestNode nodeId");
    assert!(node_id > 0.0);

    let style_params = json_obj(vec![("nodeId", Json::Number(node_id))]).to_json_string();
    let response = call(&mut engine, "CSS.getInlineStylesForNode", &style_params);
    let inline = result_of(&response)
        .get("inlineStyle")
        .expect("inlineStyle");
    assert_eq!(
        node_str(inline, "cssText"),
        "color: red; display: block !important"
    );
    let props = match inline.get("cssProperties") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("unexpected cssProperties: {other:?}"),
    };
    assert_eq!(props.len(), 2);
    assert_eq!(node_str(&props[0], "name"), "color");
    assert_eq!(node_str(&props[0], "value"), "red");
    assert_eq!(
        props[0].get("important").and_then(Json::as_bool),
        Some(false)
    );
    assert_eq!(node_str(&props[1], "name"), "display");
    assert_eq!(node_str(&props[1], "value"), "block");
    assert_eq!(
        props[1].get("important").and_then(Json::as_bool),
        Some(true)
    );
}

#[test]
fn emulation_set_emulated_media_updates_document() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body><p id=\"p\" style=\"color: red\">hi</p></body></html>";
    let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
    let response = call(&mut engine, "Page.setDocumentContent", &params);
    assert!(response.get("error").is_none(), "setDocumentContent failed");

    let response = call(
        &mut engine,
        "Emulation.setEmulatedMedia",
        r#"{"media":"print","features":[{"name":"prefers-color-scheme","value":"dark"}]}"#,
    );
    assert!(response.get("error").is_none());
    {
        let state = engine.state.borrow();
        assert!(state.page.doc.is_print_media());
        assert!(state.page.doc.is_dark_color_scheme());
    }

    let response = call(
        &mut engine,
        "Emulation.setEmulatedMedia",
        r#"{"media":"screen","features":[{"name":"prefers-color-scheme","value":"light"}]}"#,
    );
    assert!(response.get("error").is_none());
    {
        let state = engine.state.borrow();
        assert!(!state.page.doc.is_print_media());
        assert!(!state.page.doc.is_dark_color_scheme());
    }
}

#[test]
fn async_fetch_drains_and_delivers_response() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    engine.load_page(
        "https://example.test/",
        "<!doctype html><html><body></body></html>",
        &[],
        false,
        false,
    );
    let response = call(&mut engine, "__ks.enableAsyncFetch", r#"{"enabled":true}"#);
    assert!(response.get("error").is_none());

    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"window.__fetchResult='pending'; fetch('https://example.test/api/data', {method:'POST', headers:{'X-Test':'1'}, body:'hello'}).then(function(r){ return r.json(); }).then(function(d){ window.__fetchResult = d.value + ':' + d.n; }); 'started'"}"#,
    );
    assert!(response.get("error").is_none(), "evaluate failed");

    let response = call(&mut engine, "__ks.drainHostEvents", "{}");
    let result = result_of(&response);
    let pending = match result.get("pendingFetches") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("unexpected pendingFetches: {other:?}"),
    };
    assert_eq!(pending.len(), 1);
    let fetch = &pending[0];
    let id = node_num(fetch, "id");
    assert!(id >= 1.0);
    assert_eq!(node_str(fetch, "url"), "https://example.test/api/data");
    assert_eq!(node_str(fetch, "method"), "POST");
    assert_eq!(node_str(fetch, "bodyBase64"), "aGVsbG8=");
    let headers = match fetch.get("headers") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("unexpected headers: {other:?}"),
    };
    assert!(headers.contains(&Json::Array(vec![
        Json::String("x-test".to_owned()),
        Json::String("1".to_owned()),
    ])));
    assert!(headers.contains(&Json::Array(vec![
        Json::String("x-kitesurf-resource-type".to_owned()),
        Json::String("Fetch".to_owned()),
    ])));
    assert_eq!(result.get("nextTimerMs"), Some(&Json::Null));

    let response = call(&mut engine, "__ks.drainHostEvents", "{}");
    match result_of(&response).get("pendingFetches") {
        Some(Json::Array(items)) => assert!(items.is_empty(), "fetch re-emitted"),
        other => panic!("unexpected pendingFetches: {other:?}"),
    }

    let body = base64_encode(br#"{"value":"ok","n":7}"#);
    let deliver = json_obj(vec![
        ("id", Json::Number(id)),
        ("ok", Json::Bool(true)),
        ("status", Json::Number(200.0)),
        ("statusText", Json::String("OK".to_owned())),
        (
            "url",
            Json::String("https://example.test/api/data".to_owned()),
        ),
        (
            "headers",
            Json::Array(vec![Json::Array(vec![
                Json::String("content-type".to_owned()),
                Json::String("application/json".to_owned()),
            ])]),
        ),
        ("bodyBase64", Json::String(body)),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.deliverFetch", &deliver);
    assert!(response.get("error").is_none());

    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"window.__fetchResult","returnByValue":true}"#,
    );
    let remote = result_of(&response).get("result").expect("remote object");
    assert_eq!(node_str(remote, "value"), "ok:7");
}

#[test]
fn host_events_drain_console_cookie_and_bindings() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let response = call(
        &mut engine,
        "__ks.installBindings",
        r#"{"names":["__hostBind"]}"#,
    );
    assert!(response.get("error").is_none());
    engine.load_page(
        "https://example.test/",
        "<!doctype html><html><body></body></html>",
        &[],
        true,
        false,
    );
    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"console.warn('careful', 42); console.log('plain'); document.cookie = 'a=1'; if (typeof __hostBind !== 'function') throw new Error('missing binding'); __hostBind('payload-1'); 'ok'","returnByValue":true}"#,
    );
    assert!(response.get("error").is_none(), "evaluate failed");

    let response = call(&mut engine, "__ks.drainHostEvents", "{}");
    let result = result_of(&response);
    let console = match result.get("console") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("unexpected console: {other:?}"),
    };
    assert_eq!(console.len(), 2);
    assert_eq!(node_str(&console[0], "level"), "warn");
    assert_eq!(node_str(&console[0], "text"), "careful 42");
    assert_eq!(node_str(&console[1], "level"), "log");
    assert_eq!(node_str(&console[1], "text"), "plain");
    assert_eq!(
        result.get("cookieWrites"),
        Some(&Json::Array(vec![Json::String("a=1".to_owned())]))
    );
    let bindings = match result.get("bindings") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("unexpected bindings: {other:?}"),
    };
    assert_eq!(bindings.len(), 1);
    assert_eq!(node_str(&bindings[0], "name"), "__hostBind");
    assert_eq!(node_str(&bindings[0], "payload"), "payload-1");
    assert!(
        engine
            .state
            .borrow()
            .console_logs
            .contains(&"careful 42".to_owned())
    );
}

#[test]
fn host_web_storage_syncs_local_and_session_maps() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let seed = json_obj(vec![
        ("area", Json::String("local".to_owned())),
        ("op", Json::String("seed".to_owned())),
        (
            "entries",
            Json::Array(vec![
                Json::Array(vec![
                    Json::String("a".to_owned()),
                    Json::String("1".to_owned()),
                ]),
                Json::Array(vec![
                    Json::String("b".to_owned()),
                    Json::String("2".to_owned()),
                ]),
            ]),
        ),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.webStorage", &seed);
    assert_eq!(
        result_of(&response).get("seq").and_then(Json::as_f64),
        Some(0.0)
    );
    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"localStorage.getItem('a') + ',' + localStorage.getItem('b')","returnByValue":true}"#,
    );
    let remote = result_of(&response).get("result").expect("remote");
    assert_eq!(node_str(remote, "value"), "1,2");

    let set = json_obj(vec![
        ("op", Json::String("set".to_owned())),
        ("key", Json::String("c".to_owned())),
        ("value", Json::String("3".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.webStorage", &set);
    assert!(response.get("error").is_none());

    let response = call(&mut engine, "__ks.webStorage", r#"{"op":"entries"}"#);
    let entries = match result_of(&response).get("entries") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("unexpected entries: {other:?}"),
    };
    assert_eq!(entries.len(), 3);
    assert_eq!(
        entries[2],
        Json::Array(vec![
            Json::String("c".to_owned()),
            Json::String("3".to_owned()),
        ])
    );

    let response = call(
        &mut engine,
        "__ks.webStorage",
        r#"{"op":"remove","key":"b"}"#,
    );
    assert!(response.get("error").is_none());
    let response = call(&mut engine, "__ks.webStorage", r#"{"op":"entries"}"#);
    let entries = match result_of(&response).get("entries") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("unexpected entries: {other:?}"),
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0],
        Json::Array(vec![
            Json::String("a".to_owned()),
            Json::String("1".to_owned()),
        ])
    );
    assert_eq!(
        entries[1],
        Json::Array(vec![
            Json::String("c".to_owned()),
            Json::String("3".to_owned()),
        ])
    );

    let response = call(&mut engine, "__ks.webStorage", r#"{"op":"clear"}"#);
    assert!(response.get("error").is_none());
    let response = call(&mut engine, "__ks.webStorage", r#"{"op":"entries"}"#);
    match result_of(&response).get("entries") {
        Some(Json::Array(items)) => assert!(items.is_empty()),
        other => panic!("unexpected entries: {other:?}"),
    }

    let session = json_obj(vec![
        ("area", Json::String("session".to_owned())),
        ("op", Json::String("set".to_owned())),
        ("key", Json::String("s".to_owned())),
        ("value", Json::String("v".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.webStorage", &session);
    assert!(response.get("error").is_none());
    assert_eq!(
        engine
            .state
            .borrow()
            .session_storage
            .get("s")
            .map(String::as_str),
        Some("v")
    );
    assert!(engine.state.borrow().local_storage.is_empty());
}

#[test]
fn init_scripts_run_before_inline_scripts_on_load_page() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let params = json_obj(vec![
        (
            "scripts",
            Json::Array(vec![Json::String(
                "window.__order = (window.__order || '') + 'init;';".to_owned(),
            )]),
        ),
        ("userAgent", Json::String("TestUA/1.0".to_owned())),
        ("referrer", Json::String("https://ref.test/".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.setInitScripts", &params);
    assert!(response.get("error").is_none());

    let html = "<!doctype html><html><body><script>window.__order = (window.__order || '') + 'page;';</script></body></html>";
    let metrics = engine.load_page("https://example.test/", html, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

    let result = engine
        .eval_js("window.__order + '|' + navigator.userAgent + '|' + document.referrer")
        .expect("eval");
    assert_eq!(result, "init;page;|TestUA/1.0|https://ref.test/");
}

#[test]
fn pump_timers_fires_due_timeouts_without_advancing_far() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body><script>window.__fired = false; setTimeout(function(){ window.__fired = true; }, 5000);</script></body></html>";
    let metrics = engine.load_page("https://example.test/", html, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

    let response = call(&mut engine, "__ks.drainHostEvents", "{}");
    let next = result_of(&response)
        .get("nextTimerMs")
        .and_then(Json::as_f64);
    assert_eq!(next, Some(5000.0));

    let response = call(&mut engine, "__ks.pumpTimers", r#"{"advanceMs":4999}"#);
    let result = result_of(&response);
    assert_eq!(result.get("fired").and_then(Json::as_f64), Some(0.0));
    assert_eq!(result.get("nextTimerMs").and_then(Json::as_f64), Some(1.0));

    let response = call(&mut engine, "__ks.pumpTimers", r#"{"advanceMs":1}"#);
    let result = result_of(&response);
    assert_eq!(result.get("fired").and_then(Json::as_f64), Some(1.0));
    assert_eq!(result.get("nextTimerMs"), Some(&Json::Null));

    let fired = engine.eval_js("window.__fired").expect("eval fired");
    assert_eq!(fired, "true");
}

#[test]
fn navigation_keeps_page_globals_storage_and_cookie_across_origins() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html_a = r#"<!doctype html><html><body><script>localStorage.setItem('k','A'); sessionStorage.setItem('s','A'); document.cookie='c=A; path=/'; window.__secret='A';</script></body></html>"#;
    let metrics = engine.load_page("https://a.test/", html_a, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    let html_b = r#"<!doctype html><html><body><p id="p">b</p></body></html>"#;
    engine.load_page("https://b.test/", html_b, &[], true, false);
    let out = engine
        .eval_js(
            "JSON.stringify({global: typeof window.__secret, local: localStorage.getItem('k'), session: sessionStorage.getItem('s'), cookie: document.cookie})",
        )
        .expect("eval");
    assert_eq!(
        out,
        r#"{"global":"string","local":"A","session":"A","cookie":"c=A"}"#
    );
}

#[test]
fn stale_cdp_object_and_node_ids_alias_after_navigation() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html_a = r#"<!doctype html><html><body><div id="a">A</div></body></html>"#;
    engine.load_page("https://a.test/", html_a, &[], false, false);
    let response = call(
        &mut engine,
        "Runtime.evaluate",
        r#"{"expression":"globalThis.__secret_obj = {secret:'A'}; globalThis.__secret_obj","returnByValue":false}"#,
    );
    let remote = result_of(&response).get("result").expect("remote object");
    let object_id = node_str(remote, "objectId").to_owned();
    assert_eq!(object_id, "obj:1");

    let doc = call(&mut engine, "DOM.getDocument", r#"{"depth":0}"#);
    let root_id = result_of(&doc)
        .get("root")
        .and_then(|root| root.get("nodeId"))
        .and_then(Json::as_f64)
        .expect("root id");
    let query = json_obj(vec![
        ("nodeId", Json::Number(root_id)),
        ("selector", Json::String("#a".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "DOM.querySelector", &query);
    let old_node = result_of(&response)
        .get("nodeId")
        .and_then(Json::as_f64)
        .expect("node id");

    let html_b = r#"<!doctype html><html><body><div id="b">B</div></body></html>"#;
    engine.load_page("https://b.test/", html_b, &[], false, false);

    let call_params = json_obj(vec![
        ("objectId", Json::String(object_id)),
        (
            "functionDeclaration",
            Json::String("function(){return this.secret}".to_owned()),
        ),
        ("returnByValue", Json::Bool(true)),
    ])
    .to_json_string();
    let response = call(&mut engine, "Runtime.callFunctionOn", &call_params);
    let value = result_of(&response)
        .get("result")
        .and_then(|result| result.get("value"))
        .and_then(Json::as_str)
        .unwrap_or("");
    assert_eq!(value, "A");

    let outer_params = json_obj(vec![("nodeId", Json::Number(old_node))]).to_json_string();
    let response = call(&mut engine, "DOM.getOuterHTML", &outer_params);
    let outer = result_of(&response)
        .get("outerHTML")
        .and_then(Json::as_str)
        .unwrap_or("");
    assert!(outer.contains("id=\"b\""), "outerHTML: {outer}");

    let tamper = engine
        .eval_js("__ks_cdp_objs['obj:1'] = {secret:'tampered'}; typeof __ks_cdp_objs")
        .expect("tamper");
    assert_eq!(tamper, "object");
    let response = call(&mut engine, "Runtime.callFunctionOn", &call_params);
    let value = result_of(&response)
        .get("result")
        .and_then(|result| result.get("value"))
        .and_then(Json::as_str)
        .unwrap_or("");
    assert_eq!(value, "tampered");
}

#[test]
fn node_id_and_raw_object_id_alias_another_engine() {
    let mut a = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let mut b = WaveWindEngine::new(800.0, 600.0).expect("engine");
    a.load_page(
        "https://a.test/",
        r#"<!doctype html><html><body><div id="a">A</div></body></html>"#,
        &[],
        false,
        false,
    );
    b.load_page(
        "https://b.test/",
        r#"<!doctype html><html><body><div id="b">B</div></body></html>"#,
        &[],
        false,
        false,
    );
    let doc_a = call(&mut a, "DOM.getDocument", r#"{"depth":0}"#);
    let root_a = result_of(&doc_a)
        .get("root")
        .and_then(|root| root.get("nodeId"))
        .and_then(Json::as_f64)
        .expect("root id");
    let query = json_obj(vec![
        ("nodeId", Json::Number(root_a)),
        ("selector", Json::String("#a".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut a, "DOM.querySelector", &query);
    let node_a = result_of(&response)
        .get("nodeId")
        .and_then(Json::as_f64)
        .expect("node id");
    let outer_params = json_obj(vec![("nodeId", Json::Number(node_a))]).to_json_string();
    let response = call(&mut b, "DOM.getOuterHTML", &outer_params);
    let outer = result_of(&response)
        .get("outerHTML")
        .and_then(Json::as_str)
        .unwrap_or("");
    assert!(outer.contains("id=\"b\""), "outerHTML: {outer}");

    let eval_a = call(
        &mut a,
        "Runtime.evaluate",
        r#"{"expression":"({secret:'A'})","returnByValue":false}"#,
    );
    let eval_b = call(
        &mut b,
        "Runtime.evaluate",
        r#"{"expression":"({secret:'B'})","returnByValue":false}"#,
    );
    let id_a = node_str(
        result_of(&eval_a).get("result").expect("remote object"),
        "objectId",
    )
    .to_owned();
    let id_b = node_str(
        result_of(&eval_b).get("result").expect("remote object"),
        "objectId",
    )
    .to_owned();
    assert_eq!(id_a, id_b);
    let call_params = json_obj(vec![
        ("objectId", Json::String(id_a)),
        (
            "functionDeclaration",
            Json::String("function(){return this.secret}".to_owned()),
        ),
        ("returnByValue", Json::Bool(true)),
    ])
    .to_json_string();
    let response = call(&mut b, "Runtime.callFunctionOn", &call_params);
    let value = result_of(&response)
        .get("result")
        .and_then(|result| result.get("value"))
        .and_then(Json::as_str)
        .unwrap_or("");
    assert_eq!(value, "B");
}

#[test]
fn frame_evaluation_reads_parent_globals_and_sandbox_is_unenforced() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = r#"<!doctype html><html><head><title>parent-title</title></head><body><div id="foo">parent-named</div><iframe id="s" sandbox></iframe></body></html>"#;
    let metrics = engine.load_page("https://parent.test/", html, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    let setup = engine
        .eval_js("localStorage.setItem('k','parent'); document.cookie='c=parent'; 'ok'")
        .expect("setup");
    assert_eq!(setup, "ok");
    let query = json_obj(vec![("selector", Json::String("#s".to_owned()))]).to_json_string();
    let response = call(&mut engine, "DOM.querySelector", &query);
    let iframe_id = result_of(&response)
        .get("nodeId")
        .and_then(Json::as_f64)
        .expect("iframe node id");
    let install = json_obj(vec![
        ("frameId", Json::String("frame-1".to_owned())),
        ("ownerBackendNodeId", Json::Number(iframe_id)),
        (
            "html",
            Json::String(
                r#"<!doctype html><html><body><div id="bar">frame</div></body></html>"#.to_owned(),
            ),
        ),
        ("url", Json::String("about:srcdoc".to_owned())),
        ("crossOrigin", Json::Bool(false)),
        ("failed", Json::Bool(false)),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.installIframeContent", &install);
    assert_eq!(
        result_of(&response).get("ok").and_then(Json::as_bool),
        Some(true)
    );
    let frame_params = json_obj(vec![
        (
            "expression",
            Json::String(
                "JSON.stringify({parentDoc: parent.document.title, named: typeof foo, ownNamed: typeof bar, location: location.href, storage: localStorage.getItem('k'), cookie: document.cookie})"
                    .to_owned(),
            ),
        ),
        ("frameId", Json::String("frame-1".to_owned())),
        ("returnByValue", Json::Bool(true)),
    ])
    .to_json_string();
    let response = call(&mut engine, "Runtime.evaluate", &frame_params);
    let value = result_of(&response)
        .get("result")
        .and_then(|result| result.get("value"))
        .and_then(Json::as_str)
        .unwrap_or("");
    assert!(
        value.contains("\"parentDoc\":\"parent-title\""),
        "frame eval: {value}"
    );
    assert!(
        value.contains("\"named\":\"object\""),
        "frame eval: {value}"
    );
    assert!(
        value.contains("\"ownNamed\":\"object\""),
        "frame eval: {value}"
    );
    assert!(
        value.contains("\"location\":\"https://parent.test/\""),
        "frame eval: {value}"
    );
    assert!(
        value.contains("\"storage\":\"parent\""),
        "frame eval: {value}"
    );
    assert!(
        value.contains("\"cookie\":\"c=parent\""),
        "frame eval: {value}"
    );
}

#[test]
fn post_message_to_iframe_content_window_delivers_to_parent() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = r#"<!doctype html><html><body><iframe id="f"></iframe></body></html>"#;
    engine.load_page("https://parent.test/", html, &[], false, false);
    let query = json_obj(vec![("selector", Json::String("#f".to_owned()))]).to_json_string();
    let response = call(&mut engine, "DOM.querySelector", &query);
    let iframe_id = result_of(&response)
        .get("nodeId")
        .and_then(Json::as_f64)
        .expect("iframe node id");
    let install = json_obj(vec![
        ("frameId", Json::String("frame-1".to_owned())),
        ("ownerBackendNodeId", Json::Number(iframe_id)),
        ("html", Json::String(String::new())),
        ("url", Json::String("https://other.test/".to_owned())),
        ("crossOrigin", Json::Bool(true)),
        ("failed", Json::Bool(false)),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.installIframeContent", &install);
    assert_eq!(
        result_of(&response).get("ok").and_then(Json::as_bool),
        Some(true)
    );
    engine
        .eval_js(
            "window.__got = []; window.addEventListener('message', function(e){ window.__got.push(e.data + ':' + e.origin + ':' + (e.source === window)); }); 'ok'",
        )
        .expect("listener");
    engine
        .eval_js("document.getElementById('f').contentWindow.postMessage('hi', '*'); 'ok'")
        .expect("post");
    let got = engine.eval_js("JSON.stringify(window.__got)").expect("got");
    assert_eq!(got, r#"["hi:https://parent.test/:true"]"#);
}

#[test]
fn window_named_tag_cache_survives_navigation() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    engine.load_page(
        "https://a.test/",
        r#"<!doctype html><html><body><iframe name="oldframe"></iframe></body></html>"#,
        &[],
        false,
        false,
    );
    assert_eq!(
        engine.eval_js("'oldframe' in window").expect("eval"),
        "true"
    );
    engine.load_page(
        "https://b.test/",
        r#"<!doctype html><html><body><p>b</p></body></html>"#,
        &[],
        false,
        false,
    );
    assert_eq!(
        engine.eval_js("'oldframe' in window").expect("eval"),
        "true"
    );
}
