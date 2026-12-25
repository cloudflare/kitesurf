// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::WaveWindEngine;
use crate::cdp::dispatch_cdp;

fn load(html: &str) -> WaveWindEngine {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
    let response = dispatch_cdp(&mut engine, "Page.setDocumentContent", &params);
    let parsed = super::super::json::parse_json(&response).expect("response");
    assert!(parsed.get("error").is_none(), "setDocumentContent failed");
    engine
}

fn tree(engine: &mut WaveWindEngine, method: &str) -> Json {
    let params = json_obj(vec![
        ("method", Json::String(method.to_owned())),
        ("frameId", Json::String("main".to_owned())),
        ("title", Json::String("Test Page".to_owned())),
        ("url", Json::String("https://example.test/".to_owned())),
    ]);
    cdp_accessibility_tree(engine, &params).expect("accessibility tree")
}

fn nodes_of(reply: &Json) -> &[Json] {
    match reply.get("nodes") {
        Some(Json::Array(nodes)) => nodes.as_slice(),
        other => panic!("expected nodes array, got {other:?}"),
    }
}

fn role_of(node: &Json) -> &str {
    node.get("role")
        .and_then(|role| role.get("value"))
        .and_then(Json::as_str)
        .unwrap_or("")
}

fn name_of(node: &Json) -> &str {
    node.get("name")
        .and_then(|name| name.get("value"))
        .and_then(Json::as_str)
        .unwrap_or("")
}

fn prop_of<'a>(node: &'a Json, name: &str) -> Option<&'a Json> {
    let Some(Json::Array(props)) = node.get("properties") else {
        return None;
    };
    props
        .iter()
        .find(|prop| prop.get("name").and_then(Json::as_str) == Some(name))
        .and_then(|prop| prop.get("value"))
}

fn ignored_reason(node: &Json) -> &str {
    let Some(Json::Array(reasons)) = node.get("ignoredReasons") else {
        return "";
    };
    reasons
        .first()
        .and_then(|reason| reason.get("name"))
        .and_then(Json::as_str)
        .unwrap_or("")
}

const PAGE: &str = "<!doctype html><html><head><title>Test Page</title></head><body>\
        <nav aria-label=\"Site\"><a href=\"/docs\">Docs</a></nav>\
        <main><h1>Title</h1><p>Hello</p>\
        <button aria-label=\"Go\">Press</button>\
        <label for=\"email\">Email</label><input id=\"email\" type=\"text\">\
        <label><input id=\"agree\" type=\"checkbox\" checked>Agree</label>\
        <div aria-hidden=\"true\"><span>Secret</span></div>\
        <div id=\"gone\" style=\"display:none\">Hidden</div></main></body></html>";

#[test]
fn full_tree_exposes_roles_names_states_and_ignored_nodes() {
    let mut engine = load(PAGE);
    let reply = tree(&mut engine, "full");
    let nodes = nodes_of(&reply);
    let roots: Vec<&Json> = nodes
        .iter()
        .filter(|node| role_of(node) == "RootWebArea")
        .collect();
    assert_eq!(roots.len(), 1);
    assert_eq!(name_of(roots[0]), "Test Page");

    let heading = nodes
        .iter()
        .find(|node| role_of(node) == "heading" && name_of(node) == "Title")
        .expect("heading");
    assert_eq!(
        prop_of(heading, "level")
            .and_then(|value| value.get("value"))
            .and_then(Json::as_f64),
        Some(1.0)
    );
    let button = nodes
        .iter()
        .find(|node| role_of(node) == "button" && name_of(node) == "Go")
        .expect("button");
    assert_eq!(button.get("ignored").and_then(Json::as_bool), Some(false));
    let link = nodes
        .iter()
        .find(|node| role_of(node) == "link" && name_of(node) == "Docs")
        .expect("link");
    assert_eq!(link.get("ignored").and_then(Json::as_bool), Some(false));
    let textbox = nodes
        .iter()
        .find(|node| role_of(node) == "textbox" && name_of(node) == "Email")
        .expect("textbox");
    assert_eq!(
        prop_of(textbox, "focusable")
            .and_then(|value| value.get("value"))
            .and_then(Json::as_bool),
        Some(true)
    );
    let checkbox = nodes
        .iter()
        .find(|node| role_of(node) == "checkbox" && name_of(node) == "Agree")
        .expect("checkbox");
    assert_eq!(
        prop_of(checkbox, "checked")
            .and_then(|value| value.get("value"))
            .and_then(Json::as_str),
        Some("true")
    );
    assert!(
        nodes
            .iter()
            .any(|node| role_of(node) == "navigation" && name_of(node) == "Site")
    );
    assert!(nodes.iter().any(|node| role_of(node) == "main"));

    let aria_hidden = nodes
        .iter()
        .find(|node| ignored_reason(node) == "ariaHiddenElement")
        .expect("aria hidden node");
    assert_eq!(
        aria_hidden.get("ignored").and_then(Json::as_bool),
        Some(true)
    );
    assert_eq!(role_of(aria_hidden), "none");
    assert!(aria_hidden.get("name").is_none());
    assert!(
        nodes
            .iter()
            .any(|node| ignored_reason(node) == "ariaHiddenSubtree")
    );
    let gone = nodes
        .iter()
        .find(|node| ignored_reason(node) == "notRendered")
        .expect("display none node");
    assert_eq!(gone.get("ignored").and_then(Json::as_bool), Some(true));
    assert!(gone.get("childIds").is_none());
    assert!(!nodes.iter().any(|node| name_of(node) == "Hidden"));
    assert!(!nodes.iter().any(|node| name_of(node) == "Secret"));
    assert!(nodes.iter().any(|node| name_of(node) == "Hello"));
}

#[test]
fn root_query_children_partial_and_ancestors_shapes() {
    let mut engine = load(PAGE);
    let root = tree(&mut engine, "root");
    let root_node = root.get("node").expect("root node");
    assert_eq!(role_of(root_node), "RootWebArea");
    let root_children = root_node
        .get("childIds")
        .and_then(|ids| match ids {
            Json::Array(items) => items.first().and_then(Json::as_str),
            _ => None,
        })
        .expect("root child id");

    let params = json_obj(vec![
        ("method", Json::String("children".to_owned())),
        ("axId", Json::String(root_children.to_owned())),
        ("frameId", Json::String("main".to_owned())),
    ]);
    let children = cdp_accessibility_tree(&mut engine, &params).expect("children");
    let child_nodes = nodes_of(&children);
    assert!(!child_nodes.is_empty());

    let params = json_obj(vec![
        ("method", Json::String("query".to_owned())),
        ("role", Json::String("button".to_owned())),
        ("frameId", Json::String("main".to_owned())),
        ("title", Json::String("Test Page".to_owned())),
    ]);
    let query = cdp_accessibility_tree(&mut engine, &params).expect("query");
    let matches = nodes_of(&query);
    assert_eq!(matches.len(), 1);
    assert_eq!(role_of(&matches[0]), "button");
    assert_eq!(name_of(&matches[0]), "Go");

    let button_raw = matches[0]
        .get("backendDOMNodeId")
        .and_then(Json::as_f64)
        .expect("backend id");
    let params = json_obj(vec![
        ("method", Json::String("partial".to_owned())),
        ("nodeId", Json::Number(button_raw)),
        ("fetchRelatives", Json::Bool(true)),
        ("frameId", Json::String("main".to_owned())),
        ("title", Json::String("Test Page".to_owned())),
    ]);
    let partial = cdp_accessibility_tree(&mut engine, &params).expect("partial");
    let partial_nodes = nodes_of(&partial);
    assert_eq!(role_of(&partial_nodes[0]), "button");
    assert!(
        partial_nodes
            .iter()
            .any(|node| role_of(node) == "RootWebArea")
    );
    assert!(partial_nodes.iter().any(|node| role_of(node) == "main"));

    let params = json_obj(vec![
        ("method", Json::String("ancestors".to_owned())),
        ("nodeId", Json::Number(button_raw)),
        ("frameId", Json::String("main".to_owned())),
        ("title", Json::String("Test Page".to_owned())),
    ]);
    let ancestors = cdp_accessibility_tree(&mut engine, &params).expect("ancestors");
    let chain = nodes_of(&ancestors);
    assert_eq!(role_of(&chain[0]), "button");
    assert_eq!(role_of(chain.last().expect("root")), "RootWebArea");
}

#[test]
fn runtime_evaluate_and_properties_keep_unserializable_values() {
    let mut engine = load(PAGE);
    for (expression, expected) in [
        ("-0", "-0"),
        ("NaN", "NaN"),
        ("Infinity", "Infinity"),
        ("-Infinity", "-Infinity"),
        ("123n", "123n"),
    ] {
        let params = json_obj(vec![("expression", Json::String(expression.to_owned()))]);
        let response = dispatch_cdp(&mut engine, "Runtime.evaluate", &params.to_json_string());
        let parsed = super::super::json::parse_json(&response).expect("response");
        let remote = parsed
            .get("result")
            .and_then(|result| result.get("result"))
            .expect("remote");
        assert_eq!(
            remote.get("unserializableValue").and_then(Json::as_str),
            Some(expected),
            "expression {expression}"
        );
        assert!(remote.get("value").is_none(), "expression {expression}");
    }

    let params = json_obj(vec![("expression", Json::String("throw 42".to_owned()))]);
    let response = dispatch_cdp(&mut engine, "Runtime.evaluate", &params.to_json_string());
    let parsed = super::super::json::parse_json(&response).expect("response");
    let exception = parsed
        .get("result")
        .and_then(|result| result.get("exceptionDetails"))
        .and_then(|details| details.get("exception"))
        .expect("exception remote");
    assert_eq!(exception.get("type").and_then(Json::as_str), Some("number"));
    assert_eq!(exception.get("value").and_then(Json::as_f64), Some(42.0));

    let params = json_obj(vec![(
        "expression",
        Json::String("throw \"err-str\"".to_owned()),
    )]);
    let response = dispatch_cdp(&mut engine, "Runtime.evaluate", &params.to_json_string());
    let parsed = super::super::json::parse_json(&response).expect("response");
    let exception = parsed
        .get("result")
        .and_then(|result| result.get("exceptionDetails"))
        .and_then(|details| details.get("exception"))
        .expect("exception remote");
    assert_eq!(exception.get("type").and_then(Json::as_str), Some("string"));
    assert_eq!(
        exception.get("value").and_then(Json::as_str),
        Some("err-str")
    );
}

#[test]
fn runtime_get_properties_reports_descriptors_and_accessors() {
    let mut engine = load(PAGE);
    let expression = concat!(
        "var o = {a: 1};",
        "Object.defineProperty(o, 'hidden', {value: 2, enumerable: false});",
        "Object.defineProperty(o, 'acc', {get: function(){ return 3; }, enumerable: true});",
        "o"
    );
    let params = json_obj(vec![("expression", Json::String(expression.to_owned()))]);
    let response = dispatch_cdp(&mut engine, "Runtime.evaluate", &params.to_json_string());
    let parsed = super::super::json::parse_json(&response).expect("response");
    let object_id = parsed
        .get("result")
        .and_then(|result| result.get("result"))
        .and_then(|remote| remote.get("objectId"))
        .and_then(Json::as_str)
        .expect("objectId")
        .to_owned();
    let params = json_obj(vec![
        ("objectId", Json::String(object_id)),
        ("ownProperties", Json::Bool(true)),
    ]);
    let response = dispatch_cdp(
        &mut engine,
        "Runtime.getProperties",
        &params.to_json_string(),
    );
    let parsed = super::super::json::parse_json(&response).expect("response");
    let Some(Json::Array(props)) = parsed.get("result").and_then(|result| result.get("result"))
    else {
        panic!("expected properties array");
    };
    let names: Vec<&str> = props
        .iter()
        .filter_map(|prop| prop.get("name").and_then(Json::as_str))
        .collect();
    assert!(names.contains(&"a"), "names: {names:?}");
    assert!(names.contains(&"hidden"), "names: {names:?}");
    let hidden = props
        .iter()
        .find(|prop| prop.get("name").and_then(Json::as_str) == Some("hidden"))
        .expect("hidden prop");
    assert_eq!(
        hidden.get("enumerable").and_then(Json::as_bool),
        Some(false)
    );
    let acc = props
        .iter()
        .find(|prop| prop.get("name").and_then(Json::as_str) == Some("acc"))
        .expect("accessor prop");
    assert!(acc.get("get").is_some());
    assert!(acc.get("value").is_none());
}
