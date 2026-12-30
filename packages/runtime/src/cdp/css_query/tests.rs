// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::dispatch_cdp;
use super::super::json::{Json, json_obj, parse_json};
use crate::WaveWindEngine;

fn call(engine: &mut WaveWindEngine, method: &str, params: &str) -> Json {
    let response = dispatch_cdp(engine, method, params);
    parse_json(&response).expect("valid response JSON")
}

fn result_of(response: &Json) -> &Json {
    response.get("result").expect("result envelope")
}

fn setup(html: &str) -> WaveWindEngine {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
    let response = call(&mut engine, "Page.setDocumentContent", &params);
    assert!(response.get("error").is_none(), "setDocumentContent failed");
    engine
}

fn query_node(engine: &mut WaveWindEngine, selector: &str) -> u32 {
    let response = call(engine, "DOM.getDocument", r#"{"depth":-1,"pierce":false}"#);
    let root_id = result_of(&response)
        .get("root")
        .and_then(|root| root.get("nodeId"))
        .and_then(Json::as_u32)
        .expect("root nodeId");
    let params = json_obj(vec![
        ("nodeId", Json::Number(f64::from(root_id))),
        ("selector", Json::String(selector.to_owned())),
    ])
    .to_json_string();
    let response = call(engine, "DOM.querySelector", &params);
    result_of(&response)
        .get("nodeId")
        .and_then(Json::as_u32)
        .expect("query nodeId")
}

fn numbers(value: &Json) -> Vec<f64> {
    match value {
        Json::Array(items) => items.iter().filter_map(Json::as_f64).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn ancestor_and_child_node_list_handlers() {
    let mut engine =
        setup("<!doctype html><html><body><div id=\"app\"><p id=\"p\">hi</p></div></body></html>");
    let p = query_node(&mut engine, "#p");
    let params = json_obj(vec![(
        "nodeIds",
        Json::Array(vec![Json::Number(f64::from(p))]),
    )])
    .to_json_string();
    let response = call(&mut engine, "__ks.nodeAncestors", &params);
    let ancestors = result_of(&response)
        .get("ancestorIds")
        .expect("ancestorIds");
    let ids = numbers(ancestors);
    assert_eq!(ids.len(), 4, "ancestors: {ids:?}");

    let lists = json_obj(vec![
        ("nodeIds", Json::Array(vec![Json::Number(ids[0])])),
        ("depth", Json::Number(1.0)),
        ("pierce", Json::Bool(false)),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.childNodeLists", &lists);
    let list = result_of(&response)
        .get("lists")
        .and_then(|lists| match lists {
            Json::Array(items) => items.first(),
            _ => None,
        })
        .expect("first child list");
    assert_eq!(list.get("parentId").and_then(Json::as_f64), Some(ids[0]));
    match list.get("nodes") {
        Some(Json::Array(nodes)) => assert!(!nodes.is_empty()),
        other => panic!("missing nodes: {other:?}"),
    }
}

#[test]
fn ancestor_element_ids_and_selector_list_matching() {
    let mut engine = setup(
        "<!doctype html><html><body><div id=\"app\"><p class=\"x\" id=\"p\">hi</p></div></body></html>",
    );
    let p = query_node(&mut engine, "#p");
    let params = json_obj(vec![("nodeId", Json::Number(f64::from(p)))]).to_json_string();
    let response = call(&mut engine, "__ks.getAncestorElementIds", &params);
    let ids = numbers(
        result_of(&response)
            .get("ancestorIds")
            .expect("ancestorIds"),
    );
    assert_eq!(ids.len(), 3, "element ancestors: {ids:?}");

    let match_params = json_obj(vec![
        ("nodeId", Json::Number(f64::from(p))),
        (
            "selectorListText",
            Json::String("#p, .x, .missing, p.x".to_owned()),
        ),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.matchSelectorList", &match_params);
    let matches = numbers(result_of(&response).get("matches").expect("matches"));
    assert_eq!(matches, vec![0.0, 1.0, 3.0]);
}

#[test]
fn style_sheet_enumeration_and_parsing() {
    let mut engine = setup(
        "<!doctype html><html><head><style>#app, p.x { color: red !important; margin: 0; }</style></head><body><div id=\"app\"><p class=\"x\">hi</p></div></body></html>",
    );
    let response = call(&mut engine, "__ks.enumerateStyleSheets", "{}");
    let sheets = match result_of(&response).get("sheets") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("missing sheets: {other:?}"),
    };
    let inline = sheets
        .iter()
        .find(|sheet| sheet.get("isInline").and_then(Json::as_bool) == Some(true))
        .expect("inline sheet");
    assert!(
        inline
            .get("text")
            .and_then(Json::as_str)
            .unwrap_or("")
            .contains("color: red")
    );

    let parse_params = json_obj(vec![(
            "text",
            Json::String(
                "/* c */ #app, p.x { color: red !important; margin: 0; }\n@media screen { p { color: blue; } }"
                    .to_owned(),
            ),
        )])
        .to_json_string();
    let response = call(&mut engine, "__ks.parseStyleSheet", &parse_params);
    let rules = result_of(&response)
        .get("sheet")
        .and_then(|sheet| sheet.get("rules"))
        .and_then(|rules| match rules {
            Json::Array(items) => Some(items.clone()),
            _ => None,
        })
        .expect("rules");
    assert_eq!(rules.len(), 1, "top-level style rules only");
    let rule = &rules[0];
    assert_eq!(
        rule.get("selector_text").and_then(Json::as_str),
        Some("#app, p.x")
    );
    assert_eq!(rule.get("source_line").and_then(Json::as_f64), Some(0.0));
    assert_eq!(rule.get("source_column").and_then(Json::as_f64), Some(9.0));
    let declarations = match rule.get("declarations") {
        Some(Json::Array(items)) => items.clone(),
        other => panic!("missing declarations: {other:?}"),
    };
    assert_eq!(declarations.len(), 2);
    assert_eq!(
        declarations[0].get("important").and_then(Json::as_bool),
        Some(true)
    );
    let specificities = numbers(rule.get("selector_specificities").expect("specificities"));
    assert_eq!(specificities.len(), 2);
    assert!(specificities[0] > specificities[1]);
}

#[test]
fn not_rendered_and_form_state_handlers() {
    let mut engine = setup(
        "<!doctype html><html><head><style>.gone { display: none } .ghost { visibility: hidden }</style></head><body><div id=\"gone\" class=\"gone\">x</div><div id=\"ghost\" class=\"ghost\">y</div><input id=\"name\" value=\"start\"><input id=\"agree\" type=\"checkbox\" checked><select id=\"sel\"><option value=\"a\">A</option><option value=\"b\" selected>B</option></select><textarea id=\"notes\">n</textarea></body></html>",
    );
    let gone = query_node(&mut engine, "#gone");
    let ghost = query_node(&mut engine, "#ghost");
    let response = call(
        &mut engine,
        "__ks.notRenderedNodeIds",
        r#"{"includeReadStamp":true}"#,
    );
    let display_none = numbers(
        result_of(&response)
            .get("displayNone")
            .expect("displayNone"),
    );
    let invisible = numbers(result_of(&response).get("invisible").expect("invisible"));
    assert!(display_none.contains(&f64::from(gone)));
    assert!(invisible.contains(&f64::from(ghost)));
    assert!(result_of(&response).get("readStamp").is_some());

    let response = call(
        &mut engine,
        "__ks.formStateSnapshot",
        r#"{"includeReadStamp":true}"#,
    );
    let values = result_of(&response)
        .get("values")
        .and_then(|values| match values {
            Json::Array(items) => Some(items.clone()),
            _ => None,
        })
        .expect("values");
    assert_eq!(values.len(), 3, "name, select and textarea");
    let checked = result_of(&response)
        .get("checked")
        .and_then(|checked| match checked {
            Json::Array(items) => Some(items.clone()),
            _ => None,
        })
        .expect("checked");
    assert_eq!(checked.len(), 1);
    match &checked[0] {
        Json::Array(pair) => {
            assert_eq!(pair.get(1).and_then(Json::as_bool), Some(true));
        }
        other => panic!("bad checked pair: {other:?}"),
    }
}

#[test]
fn set_control_value_as_user_updates_and_dispatches_events() {
    let mut engine = setup(
        "<!doctype html><html><body><input id=\"name\" value=\"before\"><input id=\"agree\" type=\"checkbox\"><select id=\"sel\"><option value=\"a\">A</option><option value=\"b\">B</option><option value=\"c\" disabled>C</option></select><script>window.events = []; for (const id of ['name','sel']) { const el = document.getElementById(id); el.addEventListener('input', () => events.push(id + ':input')); el.addEventListener('change', () => events.push(id + ':change')); }</script></body></html>",
    );
    let name = query_node(&mut engine, "#name");
    let params = json_obj(vec![
        ("nodeId", Json::Number(f64::from(name))),
        ("value", Json::String("after".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.setControlValueAsUser", &params);
    assert_eq!(
        result_of(&response).get("changed").and_then(Json::as_bool),
        Some(true)
    );
    assert_eq!(
        result_of(&response).get("value").and_then(Json::as_str),
        Some("after")
    );
    let events = engine.eval_js("window.events.join(',')").expect("events");
    assert_eq!(events, "name:input,name:change");

    let agree = query_node(&mut engine, "#agree");
    let params = json_obj(vec![
        ("nodeId", Json::Number(f64::from(agree))),
        ("value", Json::Bool(true)),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.setControlValueAsUser", &params);
    assert_eq!(
        result_of(&response).get("changed").and_then(Json::as_bool),
        Some(true)
    );
    let checked = engine
        .eval_js("document.getElementById('agree').checked")
        .expect("checked");
    assert_eq!(checked, "true");

    let sel = query_node(&mut engine, "#sel");
    let params = json_obj(vec![
        ("nodeId", Json::Number(f64::from(sel))),
        ("value", Json::String("b".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.setControlValueAsUser", &params);
    assert_eq!(
        result_of(&response).get("value").and_then(Json::as_str),
        Some("b")
    );
    let params = json_obj(vec![
        ("nodeId", Json::Number(f64::from(sel))),
        ("value", Json::String("c".to_owned())),
    ])
    .to_json_string();
    let response = call(&mut engine, "__ks.setControlValueAsUser", &params);
    assert_eq!(
        result_of(&response).get("error").and_then(Json::as_str),
        Some("no such option")
    );
}
