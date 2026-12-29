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

const HOST: &str = "e.example";
const URL: &str = "https://e.example/m";
const PH: &str = "{u}";
const LIT: &str = "\"https://e.example/m\"";
const REQUIRED: &str = "background-image|mask-image|border-image-source|list-style-image|\
cursor|content|filter|clip-path|-webkit-mask-box-image-source|-webkit-box-reflect|offset-path|\
marker-start|fill|shape-outside";

const ELSEWHERE: &[(&str, &str, &str)] = &[
    ("list-style", "url(\"https://e.example/m\") attr(data-m)", "inside"),
    ("content", "url(\"https://e.example/m\") attr(data-m)", "x"),
    ("cursor", "url(\"https://e.example/m\") attr(data-m type(<number>)) attr(data-m type(<number>)), auto", "1"),
    ("background", "url(\"https://e.example/m\") attr(data-m type(<length>))", "10px"),
    ("border-image", "url(\"https://e.example/m\") attr(data-m type(<number>))", "30"),
    ("mask", "url(\"https://e.example/m\") attr(data-m type(<length>))", "10px"),
];

fn templates() -> Vec<String> {
    let base = "url({u})|src({u})|image-set({u} 1x)|-webkit-image-set({u} 1x)|image-set(url({u}) 1x)|\
        -webkit-image-set(url({u}) 1x)|image-set({u} 1x), auto|-webkit-cross-fade(url({u}), none, 50%)|\
        cross-fade(url({u}), none, 50%)|image(url({u}))|image({u})|light-dark(url({u}), none)";
    let mut out: Vec<String> = base.split('|').map(str::to_owned).collect();
    let suffixes = " 1| 1 1, auto|, auto| 1, auto| 1 1, pointer| no-repeat| 0 0 / cover no-repeat|\
        center / cover no-repeat| 30 round| 10 / 20 / 5 round| fill| red| none| / \"alt\"|\
        blur(2px)|, none";
    for suffix in suffixes.split('|') {
        out.push(format!("url({PH}){suffix}"));
    }
    for prefix in ["\"x\" ", "below ", "below 10px "] {
        out.push(format!("{prefix}url({PH})"));
    }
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
            let value = styles.pool.serialize_property(id, name)?;
            value.contains(HOST).then(|| format!("{name}={value}"))
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Kind {
    Replace(&'static str),
    Fallback(&'static str),
    Var(&'static str, &'static str, bool),
    Registered(&'static str, &'static str, bool),
    Whole,
    Escapes,
    Comment,
    Split,
}

#[derive(Default)]
struct Case {
    decls: String,
    value: String,
    data_v: Option<String>,
    parent: Option<String>,
}

type Channel = (&'static str, String, Kind);

macro_rules! ch {
    ($name:literal, $at:literal, $kind:expr) => {
        ($name, $at.to_owned(), $kind)
    };
}

fn channels() -> Vec<Channel> {
    vec![
        ch!("attr", "", Kind::Replace("attr(data-m)")),
        ch!("attr-url", "", Kind::Replace("attr(data-m type(<url>))")),
        ch!(
            "attr-string",
            "",
            Kind::Replace("attr(data-m type(<string>))")
        ),
        ch!("attr-raw", "", Kind::Replace("attr(data-m raw-string)")),
        ch!("fallback", "", Kind::Fallback(LIT)),
        ch!(
            "var-a",
            "",
            Kind::Var("--a: attr(data-m);", "var(--a)", false)
        ),
        ch!(
            "var-inherit",
            "",
            Kind::Var("--a: attr(data-m);", "var(--a)", true)
        ),
        ch!(
            "var-two",
            "",
            Kind::Var("--a: attr(data-m); --b: var(--a);", "var(--b)", false)
        ),
        ch!(
            "var-missing",
            "",
            Kind::Var("", "var(--missing, attr(data-m))", false)
        ),
        ch!("escapes", "", Kind::Escapes),
        ch!("comment", "", Kind::Comment),
        ch!("split", "", Kind::Split),
        ch!("whole", "", Kind::Whole),
        ch!(
            "reg-star",
            "@property --r{syntax:\"*\";inherits:false}",
            Kind::Registered("--r: attr(data-m);", "var(--r)", false)
        ),
        ch!(
            "reg-url",
            "@property --r{syntax:\"<url>\";inherits:false;initial-value:url(about:blank)}",
            Kind::Registered("--r: url(attr(data-m));", "var(--r)", true)
        ),
        ch!(
            "reg-image",
            "@property --r{syntax:\"<image>\";inherits:false;initial-value:url(about:blank)}",
            Kind::Registered("--r: url(attr(data-m));", "var(--r)", true)
        ),
        ch!(
            "reg-string",
            "@property --r{syntax:\"<string>\";inherits:false;initial-value:\"x\"}",
            Kind::Registered("--r: attr(data-m);", "var(--r)", false)
        ),
    ]
}

fn literal(t: &str) -> String {
    t.replace(PH, LIT)
}

fn fill(t: &str, expr: &str) -> String {
    t.replace(PH, expr)
}

fn sub_url(t: &str, url_expr: &str, expr: &str) -> String {
    let url = format!("url({PH})");
    if t.contains(&url) {
        t.replace(&url, url_expr)
    } else {
        fill(t, expr)
    }
}

fn build(kind: Kind, t: &str) -> Case {
    let mut case = Case::default();
    match kind {
        Kind::Replace(e) => case.value = fill(t, e),
        Kind::Fallback(e) => case.value = fill(t, &format!("attr(data-missing, {e})")),
        Kind::Var(d, e, parent) => {
            case.value = fill(t, e);
            case.decls = d.to_owned();
            case.parent = parent.then(|| d.to_owned());
        }
        Kind::Registered(d, e, replace) => {
            case.value = if replace {
                sub_url(t, e, e)
            } else {
                fill(t, e)
            };
            case.decls = d.to_owned();
        }
        Kind::Whole => {
            case.value = "attr(data-v type(*))".to_owned();
            case.data_v = Some(literal(t));
        }
        Kind::Escapes => case.value = fill(&t.replace("url(", "u\\72l("), "\\61 ttr(data-m)"),
        Kind::Comment => case.value = fill(&t.replace("url(", "url/**/("), "attr(/*c*/ data-m)"),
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
    let mut accepted = Vec::new();
    for template in templates() {
        let lit = literal(&template);
        let mut css = String::new();
        let mut dom = TestDom::new();
        let root = dom.root();
        let mut nodes = Vec::with_capacity(props.len());
        for (i, &prop) in props.iter().enumerate() {
            css.push_str(&format!(".c{i}{{{}: {lit}}}", prop_name(prop)));
            let node = dom.create_element("div");
            dom.set_attr(node, "class", &format!("c{i}"));
            dom.append_child(root, node);
            nodes.push(node);
        }
        let styles = resolve(&dom, &css);
        for (i, &prop) in props.iter().enumerate() {
            let id = styles.style_for(nodes[i].as_usize());
            if !leaks(&styles, id, prop).is_empty() {
                accepted.push((prop, template.clone()));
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
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut css = at.to_owned();
    let mut checks = Vec::with_capacity(pairs.len());
    for (i, (prop, template)) in pairs.iter().enumerate() {
        let case = build(kind, template);
        let node = dom.create_element("div");
        dom.set_attr(node, "class", &format!("c{i}"));
        dom.set_attr(node, "data-m", URL);
        case.data_v
            .iter()
            .for_each(|v| dom.set_attr(node, "data-v", v));
        if let Some(pd) = &case.parent {
            let parent = dom.create_element("div");
            dom.set_attr(parent, "class", &format!("p{i}"));
            dom.set_attr(parent, "data-m", URL);
            dom.append_child(root, parent);
            dom.append_child(parent, node);
            if ctx == "inline" {
                dom.set_attr(parent, "style", pd);
            } else {
                css.push_str(&format!(".p{i}{{{pd}}}"));
            }
        } else {
            dom.append_child(root, node);
        }
        let decls = case.parent.as_ref().map_or(case.decls.as_str(), |_| "");
        let body = format!("{decls} {}: {};", prop_name(*prop), case.value);
        match ctx {
            "rule" => css.push_str(&format!(".c{i}{{{body}}}")),
            "supports" => css.push_str(&format!("@supports (display: block){{.c{i}{{{body}}}}}")),
            "nested" => css.push_str(&format!(".c{i}{{&{{{body}}}}}")),
            "inline" => dom.set_attr(node, "style", &body),
            _ => css.push_str(&format!(".c{i}::before{{content:\"\";{body}}}")),
        }
        checks.push((node, *prop, template));
    }
    let styles = resolve(&dom, &css);
    for (node, prop, template) in checks {
        let id = if ctx == "before" {
            let Some(id) = styles.pseudo_style_for(node.as_usize(), PseudoElement::Before) else {
                if !expect_leak {
                    failures.push(format!(
                        "[{ch_name} {ctx}] {} {template}: no ::before",
                        prop_name(prop)
                    ));
                }
                continue;
            };
            id
        } else {
            styles.style_for(node.as_usize())
        };
        let found = leaks(&styles, id, prop);
        let pn = prop_name(prop);
        if expect_leak {
            if found.is_empty() {
                failures.push(format!("[{ch_name}] {pn} {template}: control lost URL"));
            }
        } else {
            for leak in found {
                failures.push(format!("[{ch_name} {ctx}] {pn} {template} -> {leak}"));
            }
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
    let control: Channel = ch!(
        "var-control",
        "",
        Kind::Var("--a: \"https://e.example/m\";", "var(--a)", false)
    );
    run_batch(&accepted, &control, "rule", true, &mut failures);
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut css = String::new();
    let mut checks = Vec::new();
    for (i, &(name, value, data_m)) in ELSEWHERE.iter().enumerate() {
        let node = dom.create_element("div");
        dom.set_attr(node, "class", &format!("c{i}"));
        dom.set_attr(node, "data-m", data_m);
        dom.append_child(root, node);
        css.push_str(&format!(".c{i}{{{name}: {value}}}"));
        let prop = lookup_property(name)
            .map(Prop::Long)
            .or_else(|| lookup_shorthand(name).map(Prop::Short))
            .expect("known property");
        checks.push((node, prop, name));
    }
    let styles = resolve(&dom, &css);
    for (node, prop, name) in checks {
        let id = styles.style_for(node.as_usize());
        if leaks(&styles, id, prop).is_empty() {
            failures.push(format!("elsewhere control dropped literal URL in {name}"));
        }
    }
    assert!(
        failures.is_empty(),
        "attr URL leaks ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
