// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::*;
use crate::DomHandle;
use sand::properties::PropertyId;

const PAGE: &str = include_str!("../../../tests_data/computed_chrome.html");
const FIXTURE: &str = include_str!("../../../tests_data/computed_chrome.json");

#[test]
fn for_each_longhand_skips_custom() {
    let mut count = 0usize;
    let mut has_color = false;
    for_each_longhand(|id| {
        count += 1;
        assert_ne!(id, PropertyId::Custom);
        has_color |= property_meta(id).name() == "color";
    });
    assert!(count > 100, "{count}");
    assert!(has_color);
}

#[test]
fn an_element_with_initial_values_still_has_a_style_id() {
    let dom = DomHandle::new("<!DOCTYPE html><span id=t></span>", "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let external = dom.query_selector("#t").unwrap() as u32;
    let node = dom.resolve_node_id(external).unwrap();
    let doc = dom.doc.borrow();
    let style = doc
        .dom
        .style_id(node)
        .expect("rendered span has a style id");
    assert_ne!(style, StyleId::INITIAL);
    let styles = doc.dom.styles();
    let props = computed_props(&doc, node, &styles, None);
    assert!(!props.is_empty());
    let display = props
        .iter()
        .find(|p| p.name == "display")
        .map(|p| p.value.as_str());
    assert_eq!(display, Some("inline"));
}

fn chrome_known(fixture: &Value) -> BTreeMap<(String, String), String> {
    let mut known = BTreeMap::new();
    let reasons = fixture.get("known_reasons").and_then(|r| r.as_object());
    let Some(entries) = fixture.get("known").and_then(|k| k.as_array()) else {
        return known;
    };
    for entry in entries {
        let Some(pair) = entry.as_array() else {
            continue;
        };
        let probe = pair.first().and_then(|v| v.as_str()).unwrap_or("");
        let prop = pair.get(1).and_then(|v| v.as_str()).unwrap_or("");
        let reason = reasons
            .and_then(|r| r.get(prop))
            .and_then(|v| v.as_str())
            .unwrap_or("known difference")
            .to_string();
        known.insert((probe.to_string(), prop.to_string()), reason);
    }
    known
}

#[test]
fn computed_props_match_chrome_fixture() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
    let props: Vec<String> = fixture["props"]
        .as_array()
        .expect("props array")
        .iter()
        .map(|p| p.as_str().expect("prop name").to_string())
        .collect();
    let baseline: BTreeMap<String, String> = fixture["baseline"]
        .as_object()
        .expect("baseline object")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
        .collect();
    let mut supported = BTreeSet::new();
    for_each_longhand(|id| {
        supported.insert(property_meta(id).name().to_string());
    });
    let known = chrome_known(&fixture);

    let dom = DomHandle::new(PAGE, "https://example.test/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let mut unsupported = BTreeSet::new();
    let mut differences: Vec<(String, String, String, String)> = Vec::new();
    let mut by_property: BTreeMap<String, usize> = BTreeMap::new();
    let elements = fixture["elements"].as_array().expect("elements array");
    for element in elements {
        let probe = element["probe"].as_str().expect("probe");
        let pseudo = element["pseudo"].as_str();
        let label = match pseudo {
            Some(p) => format!("{probe}::{p}"),
            None => probe.to_string(),
        };
        let overrides = element["values"].as_object().expect("values object");
        let mut kitesurf: BTreeMap<String, String> = BTreeMap::new();
        if probe != "detached" {
            let selector = format!(r#"[data-probe="{probe}"]"#);
            let external = dom
                .query_selector(&selector)
                .unwrap_or_else(|_| panic!("selector {selector} parses"));
            assert!(external > 0, "probe {probe} is in the page");
            let node = dom.resolve_node_id(external as u32).expect("probe node");
            let doc = dom.doc.borrow();
            let computed = match pseudo {
                Some(p) => computed_pseudo_props(&doc.dom, node, p),
                None => computed_props(&doc, node, &doc.dom.styles(), None),
            };
            for prop in computed {
                kitesurf.insert(prop.name, prop.value);
            }
        }
        for prop in &props {
            let chrome = overrides
                .get(prop)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| baseline.get(prop).cloned().unwrap_or_default());
            if !supported.contains(prop) {
                if chrome != baseline.get(prop).cloned().unwrap_or_default() {
                    unsupported.insert(prop.clone());
                }
                continue;
            }
            let value = kitesurf.get(prop).cloned().unwrap_or_default();
            if value == chrome {
                continue;
            }
            let key = (label.clone(), prop.clone());
            if !known.contains_key(&key) {
                *by_property.entry(prop.clone()).or_default() += 1;
                differences.push((label.clone(), prop.clone(), chrome, value));
            }
        }
    }
    if !differences.is_empty() {
        for (label, prop, chrome, value) in &differences {
            eprintln!("DIFF {label} {prop}: chrome={chrome:?} kitesurf={value:?}");
        }
        let mut counts: Vec<_> = by_property.iter().collect();
        counts.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        for (prop, count) in counts {
            eprintln!("COUNT {prop} {count}");
        }
        panic!("{} differences from Chrome", differences.len());
    }
    if !unsupported.is_empty() {
        eprintln!(
            "unsupported Chrome properties ({}): {}",
            unsupported.len(),
            unsupported.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
}
