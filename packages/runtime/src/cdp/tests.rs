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

fn call_ok(engine: &mut WaveWindEngine, method: &str, params: &str) -> Json {
    let response = call(engine, method, params);
    assert!(response.get("error").is_none(), "{method} failed");
    response
}

fn eval_str(engine: &mut WaveWindEngine, expression: &str) -> String {
    engine.eval_js(expression).expect(expression)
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
fn ks_boa_force_collect_reports_heap_gauges() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let response = call(&mut engine, "__ks.boaForceCollect", "{}");
    let result = result_of(&response);
    let before = node_num(result, "beforeBytes");
    let after = node_num(result, "afterBytes");
    let threshold = node_num(result, "threshold");
    assert!(
        before.is_finite() && after.is_finite(),
        "before={before} after={after}"
    );
    assert!(after <= before, "after={after} before={before}");
    assert!(threshold > 0.0, "threshold={threshold}");
}

#[test]
fn ks_font_families_returns_empty_array_and_unknown_method_still_errors() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let response = call(&mut engine, "__ks.fontFamilies", "{}");
    assert_eq!(node_str(result_of(&response), "json"), "[]");
    let missing = call(&mut engine, "__ks.noSuchDiagnostic", "{}");
    let code = missing
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Json::as_f64);
    assert_eq!(code, Some(-32601.0));
}

#[test]
fn history_set_length_bridge_ignores_page_shadowing() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body><script>window.__seen = typeof __ksSetHistoryLength; globalThis.__ksSetHistoryLength = function(){ window.__hijack = 1; };</script></body></html>";
    let metrics = engine.load_page("https://example.test/", html, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    assert_eq!(eval_str(&mut engine, "window.__seen"), "undefined");
    call_ok(&mut engine, "__ks.setHistoryLength", r#"{"length":4}"#);
    let check =
        |e: &mut WaveWindEngine| eval_str(e, "history.length + '|' + (window.__hijack || 0)");
    assert_eq!(check(&mut engine), "4|0");
    let proxy = r#"{"expression":"globalThis.__ksSetHistoryLength = new Proxy(function(){ window.__hijack = 2; }, { apply: function(){ window.__hijack = 3; } }); 'ok'","returnByValue":true}"#;
    call_ok(&mut engine, "Runtime.evaluate", proxy);
    call_ok(&mut engine, "__ks.setHistoryLength", r#"{"length":6}"#);
    assert_eq!(check(&mut engine), "6|0");
    let del =
        r#"{"expression":"delete globalThis.__ksSetHistoryLength; 'ok'","returnByValue":true}"#;
    call_ok(&mut engine, "Runtime.evaluate", del);
    call_ok(&mut engine, "__ks.setHistoryLength", r#"{"length":9}"#);
    assert_eq!(check(&mut engine), "9|0");
}

#[test]
fn history_traverse_bridge_ignores_page_shadowing() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body><script>window.__seen = typeof __ksTraverseHistory; globalThis.__ksTraverseHistory = function(){ window.__hijack = 1; return false; }; history.pushState({p:2}, '', '/b');</script></body></html>";
    let metrics = engine.load_page("https://example.test/a", html, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    assert_eq!(eval_str(&mut engine, "window.__seen"), "undefined");
    let traverse = |e: &mut WaveWindEngine| {
        let response = call_ok(
            e,
            "__ks.traverseHistory",
            r#"{"delta":-1,"url":"https://example.test/a"}"#,
        );
        assert_eq!(result_of(&response).get("moved"), Some(&Json::Bool(true)));
        eval_str(e, "location.pathname + '|' + (window.__hijack || 0)")
    };
    assert_eq!(traverse(&mut engine), "/a|0");
    let proxy = r#"{"expression":"globalThis.__ksTraverseHistory = new Proxy(function(){ window.__hijack = 2; return false; }, { apply: function(){ window.__hijack = 3; return false; } }); history.pushState({p:3}, '', '/c'); 'ok'","returnByValue":true}"#;
    call_ok(&mut engine, "Runtime.evaluate", proxy);
    assert_eq!(traverse(&mut engine), "/a|0");
    let del = r#"{"expression":"delete globalThis.__ksTraverseHistory; history.pushState({p:4}, '', '/d'); 'ok'","returnByValue":true}"#;
    call_ok(&mut engine, "Runtime.evaluate", del);
    assert_eq!(traverse(&mut engine), "/a|0");
}

#[test]
fn history_seed_ignores_page_replaced_global() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html1 = "<!doctype html><html><body><script>window.__seen = typeof __ksSeedHistory; globalThis.__ksSeedHistory = new Proxy(function(){ window.__hijack = 1; }, { apply: function(){ window.__hijack = 2; } });</script></body></html>";
    let metrics = engine.load_page("https://example.test/one", html1, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    assert_eq!(eval_str(&mut engine, "window.__seen"), "undefined");
    let seed = |entries: &str, index: u32, before: u32, after: u32| {
        format!(
            r#"{{"scripts":[],"history":{{"entries":[{entries}],"index":{index},"before":{before},"after":{after}}}}}"#
        )
    };
    let entries = r#"{"url":"https://example.test/one","state":"{\"n\":1}"},{"url":"https://example.test/two","state":"{\"n\":2}"}"#;
    call_ok(&mut engine, "__ks.setInitScripts", &seed(entries, 1, 1, 2));
    let html2 = "<!doctype html><html><body><script>window.__h1 = history.length + '|' + JSON.stringify(history.state) + '|' + (window.__hijack || 0); delete globalThis.__ksSeedHistory;</script></body></html>";
    let metrics = engine.load_page("https://example.test/two", html2, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    assert_eq!(eval_str(&mut engine, "window.__h1"), "5|{\"n\":2}|0");
    let entries = r#"{"url":"https://example.test/three","state":"{\"n\":3}"}"#;
    call_ok(&mut engine, "__ks.setInitScripts", &seed(entries, 0, 0, 0));
    let html3 = "<!doctype html><html><body><script>window.__h2 = history.length + '|' + JSON.stringify(history.state) + '|' + (window.__hijack || 0);</script></body></html>";
    let metrics = engine.load_page("https://example.test/three", html3, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    assert_eq!(eval_str(&mut engine, "window.__h2"), "1|{\"n\":3}|0");
}
