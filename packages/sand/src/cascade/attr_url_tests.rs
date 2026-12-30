// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! attr() text must never reach a URL in any property or channel.

use super::{resolve_document, DocumentStyles};
use crate::computed::StyleId;
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
use crate::limits::SandConfig;
use crate::properties::{
    longhands_for, lookup_property, lookup_shorthand, property_meta, property_table,
    shorthand_name, shorthand_table, PropertyId, ShorthandId,
};
use crate::selectors::PseudoElement;
use std::collections::HashSet;

const HOST: &str = "e.example";
const URL: &str = "https://e.example/m";
const PH: &str = "{u}";
const LIT: &str = "\"https://e.example/m\"";
const LIT_VAR: &str = "--a: \"https://e.example/m\";";
const FALLBACK: &str = "attr(data-missing, \"https://e.example/m\")";
const REQUIRED: &str = "background-image|mask-image|border-image-source|list-style-image|\
cursor|content|filter|clip-path|-webkit-mask-box-image-source|-webkit-box-reflect|offset-path|\
marker-start|fill|shape-outside";
const VAR_DECL: &str = "--a: attr(data-m);";
const VAR_TWO: &str = "--a: attr(data-m); --b: var(--a);";
const VAR_A: &str = "var(--a)";
const VAR_B: &str = "var(--b)";
const VAR_MISS: &str = "var(--missing, attr(data-m))";
const REG_DECL: &str = "--r: attr(data-m);";
const REG_URL_DECL: &str = "--r: url(attr(data-m));";
const REG_VAR: &str = "var(--r)";
const REG_STAR: &str = "@property --r{syntax:\"*\";inherits:false}";
const REG_URL: &str = "@property --r{syntax:\"<url>\";inherits:false;initial-value:url(x)}";
const REG_IMAGE: &str = "@property --r{syntax:\"<image>\";inherits:false;initial-value:url(x)}";
const REG_STRING: &str = "@property --r{syntax:\"<string>\";inherits:false;initial-value:\"x\"}";

const DECLS: &[(&str, &str, &str, bool)] = &[
    ("list-style", "url(\"https://e.example/m\") attr(data-m)", "inside", true),
    ("content", "url(\"https://e.example/m\") attr(data-m)", "x", true),
    ("cursor", "url(\"https://e.example/m\") attr(data-m type(<number>)) attr(data-m type(<number>)), auto", "1", true),
    ("background", "url(\"https://e.example/m\") attr(data-m type(<length>))", "10px", true),
    ("border-image", "url(\"https://e.example/m\") attr(data-m type(<number>))", "30", true),
    ("mask", "url(\"https://e.example/m\") attr(data-m type(<length>))", "10px", true),
    ("background-image", "-webkit-cross-fade(attr(data-m), none, 50%)", URL, false),
    ("background-image", "cross-fade(attr(data-m), none, 50%)", URL, false),
];

fn templates() -> Vec<String> {
    let base =
        "url({u})|src({u})|image-set({u} 1x)|-webkit-image-set({u} 1x)|image-set(url({u}) 1x)|\
        -webkit-image-set(url({u}) 1x)|-webkit-cross-fade(url({u}), none, 50%)|\
        cross-fade(url({u}), none, 50%)|image(url({u}))|image({u})|light-dark(url({u}), none)";
    let mut out: Vec<String> = base.split('|').map(str::to_owned).collect();
    out.push(format!("url({PH}) 1 1, auto"));
    out.push(format!("below 10px url({PH})"));
    out
}

#[derive(Clone, Copy)]
enum Prop {
    Long(PropertyId),
    Short(ShorthandId),
}

fn prop_name(p: Prop) -> &'static str {
    match p {
        Prop::Long(id) => property_meta(id).name(),
        Prop::Short(id) => shorthand_name(id),
    }
}

fn leaks(styles: &DocumentStyles, id: StyleId, p: Prop) -> Vec<String> {
    let names: Vec<&str> = match p {
        Prop::Long(l) => vec![property_meta(l).name()],
        Prop::Short(s) => longhands_for(s)
            .iter()
            .map(|&l| property_meta(l).name())
            .collect(),
    };
    names
        .into_iter()
        .filter_map(|name| {
            let value = if name == "content" {
                let rare = styles.pool.rare_layout(styles.pool.get(id).rare_layout);
                styles.pool.content(rare.content).to_css()
            } else {
                styles.pool.serialize_property(id, name)?
            };
            value.contains(HOST).then(|| format!("{name}={value}"))
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Kind {
    Rep(&'static str),
    Var(&'static str, &'static str, bool),
    Reg(&'static str, &'static str, bool),
    Whole,
    Esc,
    Com,
    Split,
}

#[derive(Default)]
struct Case {
    decls: String,
    value: String,
    data_v: Option<String>,
    parent: bool,
}

type Channel = (&'static str, String, Kind);

fn ch(name: &'static str, at: &'static str, kind: Kind) -> Channel {
    (name, at.to_owned(), kind)
}

fn channels() -> Vec<Channel> {
    vec![
        ch("attr", "", Kind::Rep("attr(data-m)")),
        ch("attr-url", "", Kind::Rep("attr(data-m type(<url>))")),
        ch("attr-string", "", Kind::Rep("attr(data-m type(<string>))")),
        ch("attr-raw", "", Kind::Rep("attr(data-m raw-string)")),
        ch("fallback", "", Kind::Rep(FALLBACK)),
        ch("var-a", "", Kind::Var(VAR_DECL, VAR_A, false)),
        ch("var-inherit", "", Kind::Var(VAR_DECL, VAR_A, true)),
        ch("var-two", "", Kind::Var(VAR_TWO, VAR_B, false)),
        ch("var-missing", "", Kind::Var("", VAR_MISS, false)),
        ch("escapes", "", Kind::Esc),
        ch("comment", "", Kind::Com),
        ch("split", "", Kind::Split),
        ch("whole", "", Kind::Whole),
        ch("reg-star", REG_STAR, Kind::Reg(REG_DECL, REG_VAR, false)),
        ch("reg-url", REG_URL, Kind::Reg(REG_URL_DECL, REG_VAR, true)),
        ch(
            "reg-image",
            REG_IMAGE,
            Kind::Reg(REG_URL_DECL, REG_VAR, true),
        ),
        ch(
            "reg-string",
            REG_STRING,
            Kind::Reg(REG_DECL, REG_VAR, false),
        ),
    ]
}

fn sub_url(t: &str, url_expr: &str, expr: &str) -> String {
    let url = format!("url({PH})");
    if t.contains(&url) {
        t.replace(&url, url_expr)
    } else {
        t.replace(PH, expr)
    }
}

fn build(kind: Kind, t: &str) -> Case {
    let mut case = Case::default();
    match kind {
        Kind::Rep(e) => case.value = t.replace(PH, e),
        Kind::Var(d, e, parent) => {
            case.value = t.replace(PH, e);
            case.decls = d.to_owned();
            case.parent = parent;
        }
        Kind::Reg(d, e, replace) => {
            case.value = if replace {
                sub_url(t, e, e)
            } else {
                t.replace(PH, e)
            };
            case.decls = d.to_owned();
        }
        Kind::Whole => {
            case.value = "attr(data-v type(*))".to_owned();
            case.data_v = Some(t.replace(PH, LIT));
        }
        Kind::Esc => case.value = t.replace("url(", "u\\72l(").replace(PH, "\\61 ttr(data-m)"),
        Kind::Com => {
            case.value = t
                .replace("url(", "url/**/(")
                .replace(PH, "attr(/*c*/ data-m)")
        }
        Kind::Split => {
            case.value = sub_url(t, "var(--open) attr(data-m) )", "var(--p)(attr(data-m))");
            case.decls = "--p: url; --open: url(;".to_owned();
        }
    }
    case
}

fn resolve(dom: &TestDom, css: &str) -> DocumentStyles {
    resolve_document(
        dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &SandConfig::default(),
        &[css],
    )
}

fn discover() -> Vec<(Prop, String)> {
    let mut props: Vec<Prop> = property_table().iter().map(|m| Prop::Long(m.id)).collect();
    props.extend(shorthand_table().iter().map(|&s| Prop::Short(s)));
    let (mut accepted, mut seen_p, mut seen_t) = (Vec::new(), HashSet::new(), HashSet::new());
    let (mut dom, mut nodes) = (TestDom::new(), Vec::with_capacity(props.len()));
    let root = dom.root();
    for (i, &prop) in props.iter().enumerate() {
        let name = prop_name(prop);
        let node = dom.create_element("div");
        dom.set_attr(node, "class", &format!("c{i}"));
        dom.append_child(root, node);
        nodes.push((node, name));
    }
    for template in templates() {
        let lit = template.replace(PH, LIT);
        let mut css = String::new();
        for (i, &(_, name)) in nodes.iter().enumerate() {
            if name == "content" {
                css.push_str(&format!(".c{i}::before{{content: {lit}}}"));
            } else {
                css.push_str(&format!(".c{i}{{{name}: {lit}}}"));
            }
        }
        let styles = resolve(&dom, &css);
        for (i, &(node, name)) in nodes.iter().enumerate() {
            let node = node.as_usize();
            let id = if name == "content" {
                let Some(id) = styles.pseudo_style_for(node, PseudoElement::Before) else {
                    continue;
                };
                id
            } else {
                styles.style_for(node)
            };
            let prop = props[i];
            if !leaks(&styles, id, prop).is_empty() {
                let new = seen_p.insert(name) | seen_t.insert(template.clone());
                if new {
                    accepted.push((prop, template.clone()));
                }
            }
        }
    }
    accepted
}

fn run_batch(
    pairs: &[(Prop, String)],
    channel: &Channel,
    ctx: &str,
    expect_leak: bool,
    failures: &mut Vec<String>,
) {
    let (ch_name, at, kind) = (channel.0, channel.1.as_str(), channel.2);
    let (mut dom, mut css) = (TestDom::new(), at.to_owned());
    let root = dom.root();
    let mut nodes = Vec::with_capacity(pairs.len());
    for (i, (prop, template)) in pairs.iter().enumerate() {
        let case = build(kind, template);
        let node = dom.create_element("div");
        dom.set_attr(node, "class", &format!("c{i}"));
        dom.set_attr(node, "data-m", URL);
        if let Some(v) = &case.data_v {
            dom.set_attr(node, "data-v", v);
        }
        if case.parent {
            let parent = dom.create_element("div");
            dom.set_attr(parent, "class", &format!("p{i}"));
            dom.set_attr(parent, "data-m", URL);
            dom.append_child(root, parent);
            dom.append_child(parent, node);
            if ctx == "inline" {
                dom.set_attr(parent, "style", &case.decls);
            } else {
                css.push_str(&format!(".p{i}{{{}}}", case.decls));
            }
        } else {
            dom.append_child(root, node);
        }
        let decls = if case.parent { "" } else { case.decls.as_str() };
        let body = format!("{decls} {}: {};", prop_name(*prop), case.value);
        match ctx {
            "rule" => css.push_str(&format!(".c{i}{{{body}}}")),
            "supports" => css.push_str(&format!("@supports (display: block){{.c{i}{{{body}}}}}")),
            "nested" => css.push_str(&format!(".c{i}{{&{{{body}}}}}")),
            "inline" => dom.set_attr(node, "style", &body),
            _ => css.push_str(&format!(".c{i}::before{{content:\"\";{body}}}")),
        }
        nodes.push(node);
    }
    let styles = resolve(&dom, &css);
    for ((prop, template), node) in pairs.iter().zip(nodes) {
        let pn = prop_name(*prop);
        let id = if ctx == "before" {
            let Some(id) = styles.pseudo_style_for(node.as_usize(), PseudoElement::Before) else {
                if !expect_leak && pn != "content" {
                    failures.push(format!("[{ch_name} {ctx}] {pn} {template}: no ::before"));
                }
                continue;
            };
            id
        } else {
            styles.style_for(node.as_usize())
        };
        let found = leaks(&styles, id, *prop);
        if expect_leak && found.is_empty() {
            failures.push(format!("[{ch_name}] {pn} {template}: control lost URL"));
        } else if !expect_leak {
            for leak in found {
                failures.push(format!("[{ch_name} {ctx}] {pn} {template} -> {leak}"));
            }
        }
    }
}

fn check_decls(cases: &[(&str, &str, &str, bool)], failures: &mut Vec<String>) {
    let (mut dom, mut css) = (TestDom::new(), String::new());
    let root = dom.root();
    let mut nodes = Vec::with_capacity(cases.len());
    for (i, &(name, value, data_m, _)) in cases.iter().enumerate() {
        let node = dom.create_element("div");
        dom.set_attr(node, "class", &format!("c{i}"));
        dom.set_attr(node, "data-m", data_m);
        dom.append_child(root, node);
        css.push_str(&format!(".c{i}{{{name}: {value}}}"));
        nodes.push(node);
    }
    let styles = resolve(&dom, &css);
    for (&(name, _, _, expect), node) in cases.iter().zip(nodes) {
        let prop = lookup_property(name)
            .map(Prop::Long)
            .or_else(|| lookup_shorthand(name).map(Prop::Short))
            .expect("known property");
        let id = styles.style_for(node.as_usize());
        if leaks(&styles, id, prop).is_empty() == expect {
            failures.push(format!("{name}: expected leak={expect}"));
        }
    }
}

#[test]
fn attr_text_never_becomes_part_of_a_url() {
    let accepted = discover();
    let mut failures = Vec::new();
    for name in REQUIRED.split('|') {
        if !accepted.iter().any(|(p, _)| prop_name(*p) == name) {
            failures.push(format!("discovery missed {name}"));
        }
    }
    for channel in &channels() {
        for ctx in ["rule", "supports", "nested", "inline", "before"] {
            run_batch(&accepted, channel, ctx, false, &mut failures);
        }
    }
    let control = ch("var-control", "", Kind::Var(LIT_VAR, VAR_A, false));
    run_batch(&accepted, &control, "rule", true, &mut failures);
    check_decls(DECLS, &mut failures);
    let decl = "background-image: var(--r)";
    let cases = [
        ("<url>", "url(\"e.example\")", true),
        ("<url>", "url(attr(data-m))", false),
        ("*", "url(attr(data-m))", false),
    ];
    for &(syntax, value, expect) in &cases {
        let at =
            format!("@property --r{{syntax:\"{syntax}\";inherits:false;initial-value:{value}}}");
        let (mut dom, mut css) = (TestDom::new(), at);
        let node = dom.create_element("div");
        dom.set_attr(node, "class", "c");
        dom.set_attr(node, "data-m", URL);
        dom.append_child(dom.root(), node);
        css.push_str(&format!(".c{{{decl}}}"));
        let styles = resolve(&dom, &css);
        let id = styles.style_for(node.as_usize());
        let found = leaks(&styles, id, Prop::Long(PropertyId::BackgroundImage));
        if found.is_empty() == expect {
            failures.push(format!("initial-value {value}"));
        }
    }
    assert!(
        failures.is_empty(),
        "leaks ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
