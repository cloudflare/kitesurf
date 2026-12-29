// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Round-trip safety checks for every serialized longhand property value.

#![forbid(unsafe_code)]

use crate::cascade::apply::longhand_accepts;
use crate::cascade::{resolve_document, DocumentStyles};
use crate::computed::{StyleId, StylePool};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, NodeId, TestDom};
use crate::limits::{SandConfig, StyleLimits};
use crate::properties::{lookup_property, property_table, ValueGrammar};
use crate::syntax::{parse_stylesheet, tokenize, unescape_css, Rule, TokenKind};

const FRAGMENTS: &[&str] = &[
    "\"",
    "'",
    "\\",
    "\\41 ",
    "\\0",
    "\0",
    "\n",
    "\x0c",
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    "(([[{{",
    ";",
    "!important",
    "/*",
    "url(a b)",
    "calc(1e38 * 1px)",
    "calc(infinity)",
    "calc(NaN)",
];
const SEEDS: &[&str] = &[
    "0",
    "1",
    "10px",
    "50%",
    "red",
    "a",
    "\"a\"",
    "url(a)",
    "calc(1px)",
    "1 1",
    "auto",
    "none",
    "normal",
];

fn hostile_values() -> Vec<String> {
    let mut values = Vec::new();
    for fragment in FRAGMENTS {
        values.push((*fragment).to_owned());
        values.push(format!("\"{fragment}\""));
        values.push(format!("url({fragment})"));
        values.push(format!("a{fragment}b"));
        values.push(format!("f({fragment})"));
    }
    values
}

fn fresh_dom() -> (TestDom, NodeId) {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.append_child(dom.root(), node);
    (dom, node)
}

fn resolve_property(
    dom: &mut TestDom,
    node: NodeId,
    property: &str,
    value: &str,
) -> (DocumentStyles, StyleId) {
    dom.set_attr(node, "style", &format!("{property}: {value}"));
    let styles = resolve_document(
        dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &SandConfig::default(),
        &[],
    );
    let id = styles.style_for(node.as_usize());
    (styles, id)
}

fn unsafe_output(output: &str, property: &str) -> Option<&'static str> {
    if output.contains('\0') {
        return Some("raw NUL");
    }
    if property.starts_with("--") {
        return None;
    }
    let allow_infinity = property.starts_with("corner-") && property.ends_with("-shape");
    let tokens = tokenize(output, &StyleLimits::default());
    for token in tokens {
        if token.kind != TokenKind::Ident {
            continue;
        }
        let lower = unescape_css(token.span.slice(output)).to_ascii_lowercase();
        let word = lower.trim_start_matches('-');
        if allow_infinity && word == "infinity" {
            continue;
        }
        let non_finite = ["nan", "infinity", "inf"].iter().any(|name| {
            word.strip_prefix(name)
                .is_some_and(|unit| ["", "px", "em", "deg", "s", "ms", "fr"].contains(&unit))
        });
        if non_finite {
            return Some("non-finite number");
        }
    }
    None
}

fn check_output(
    failures: &mut Vec<String>,
    property: &str,
    input: &str,
    output: &str,
    limits: &StyleLimits,
) {
    let context = format!("{property} | input: {input:?} | output: {output:?}");
    if let Some(reason) = unsafe_output(output, property) {
        failures.push(format!("{context}: {reason}"));
        return;
    }
    let css = format!("a{{{property}:{output};--end:1}}");
    let sheet = parse_stylesheet(&css, limits);
    let mut names = Vec::new();
    let isolated = match sheet.rules.as_slice() {
        [Rule::Style(rule)] if rule.nested_rules.is_empty() => {
            let start = rule.decl_start as usize;
            let end = start + rule.decl_len as usize;
            if let Some(decls) = sheet.decls.get(start..end) {
                for decl in decls {
                    names.push(decl.name_span.slice(&css));
                }
                true
            } else {
                false
            }
        }
        _ => false,
    };
    if !isolated || names.len() != 2 || names[0] != property || names[1] != "--end" {
        failures.push(format!("{context}: declaration list does not isolate"));
        return;
    }
    let (mut dom, node) = fresh_dom();
    let (styles, id) = resolve_property(&mut dom, node, property, output);
    let accepted = property.starts_with("--")
        || lookup_property(property).is_some_and(|id| longhand_accepts(id, output, limits));
    if !accepted {
        failures.push(format!("{context}: re-parse rejected"));
        return;
    }
    match styles.pool.serialize_property(id, property) {
        Some(again) if again == output => {}
        Some(again) => failures.push(format!("{context}: re-serialized {again:?}")),
        None => failures.push(format!("{context}: no re-serialized value")),
    }
}

#[test]
fn every_serialized_property_value_reparses_safely() {
    let limits = StyleLimits::default();
    let mut failures = Vec::new();
    let mut accepted = 0usize;
    let mut properties_tested = 0usize;
    let pool = StylePool::new();
    let hostile = hostile_values();
    let (mut dom, node) = fresh_dom();
    for meta in property_table() {
        if meta.grammar == ValueGrammar::Pending {
            continue;
        }
        let name = meta.name();
        let Some(initial) = pool.serialize_property(StyleId::INITIAL, name) else {
            continue;
        };
        properties_tested += 1;
        let mut seeds = vec![initial];
        for seed in SEEDS {
            if longhand_accepts(meta.id, seed, &limits) {
                seeds.push((*seed).to_owned());
            }
        }
        let mut values = hostile.clone();
        for seed in &seeds {
            values.push(seed.clone());
            for fragment in FRAGMENTS {
                values.push(format!("{seed}{fragment}"));
                values.push(format!("{fragment}{seed}"));
            }
        }
        values.sort();
        values.dedup();
        for value in &values {
            if !longhand_accepts(meta.id, value, &limits) {
                continue;
            }
            let (styles, id) = resolve_property(&mut dom, node, name, value);
            let Some(output) = styles.pool.serialize_property(id, name) else {
                continue;
            };
            accepted += 1;
            check_output(&mut failures, name, value, &output, &limits);
        }
    }
    let mut custom_values = hostile;
    for seed in ["a", "\"a\"", "url(a)", "calc(1px)"] {
        custom_values.push(seed.to_owned());
        for fragment in FRAGMENTS {
            custom_values.push(format!("{seed}{fragment}"));
            custom_values.push(format!("{fragment}{seed}"));
        }
    }
    custom_values.sort();
    custom_values.dedup();
    for value in &custom_values {
        let (styles, id) = resolve_property(&mut dom, node, "--x", value);
        let Some(output) = styles.pool.serialize_property(id, "--x") else {
            continue;
        };
        accepted += 1;
        check_output(&mut failures, "--x", value, &output, &limits);
    }
    assert!(
        properties_tested >= 200 && accepted >= 200,
        "too few cases: {properties_tested} properties, {accepted} accepted values"
    );
    assert!(
        failures.is_empty(),
        "{} unsafe serialized values:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
