// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A rule that a script adds to a `<style>` costs what the elements it matches cost, and leaves
//! the page as if the rule had been there from the start. So does a rule that goes away.

use super::restyle_without_layout::{differences, laid_out, passes, view, BODY, RULES, SIZE};
use crate::test_support::query_selector_id;
use crate::wave_doc::FLUSH_VISITS;
use crate::DomHandle;

/// Pairs of rules of one kind. Each page gets the first one, loses it, and gets it back only to
/// have it replaced by the second.
const KINDS: [(&str, &str); 36] = [
    ("#block{color:red}", "#block{color:lime}"),
    ("#grow{height:15px}", "#grow{height:30px}"),
    (".missing{height:15px}", ".missing{height:30px}"),
    ("div>#child{font-size:20px}", "div #child{font-size:30px}"),
    ("#item+li{margin-left:9px}", "#item~li{color:red}"),
    ("div:has(#inline){padding:3px}", "ul:has(#item){color:red}"),
    ("li:nth-child(2){color:red}", "li:first-child{height:40px}"),
    ("[id=part]{padding:3px}", "[id^=pa]{padding:9px}"),
    ("*{letter-spacing:1px}", "*{letter-spacing:2px}"),
    (
        ":root{font-size:20px}#part{width:2rem}",
        ":root{font-size:30px}#part{width:2rem}",
    ),
    (
        ":root{--w:30px}#part{width:var(--w)}",
        ":root{--w:60px}#part{width:var(--w)}",
    ),
    (
        "#hover::before{content:'new'}",
        "#hover::before{content:'other'}",
    ),
    (
        "#before::before{background:red}",
        "#before::before{width:40px}",
    ),
    (
        "#arrow::before{content:none}",
        "#arrow::after{display:none}",
    ),
    ("#item::marker{content:'> '}", "#item::marker{color:red}"),
    (
        "#hover::first-letter{font-size:30px}",
        "#letter::first-letter{color:red}",
    ),
    (
        "#hover::first-line{color:red}",
        "#line::first-line{font-size:30px}",
    ),
    ("::selection{color:red}", "::selection{color:lime}"),
    (
        "@media screen{#part{width:70px}}",
        "@media print{#part{width:90px}}",
    ),
    (
        "@supports (color:red){#part{color:red}}",
        "@supports not (color:red){#part{color:red}}",
    ),
    (
        "@layer low,high;@layer high{#part{color:red}}@layer low{#part{color:lime}}",
        "@layer high,low;@layer high{#part{color:red}}@layer low{#part{color:lime}}",
    ),
    (
        "@font-face{font-family:near;src:url(/near.woff2)}#part{font-family:near}",
        "@font-face{font-family:far;src:url(/far.woff2)}#part{font-family:far}",
    ),
    (
        "@keyframes put{from,to{margin-left:5px}}#part{animation:put 9s}",
        "@keyframes put{from,to{margin-left:9px}}#part{animation:put 9s}",
    ),
    (
        "@counter-style own{system:cyclic;symbols:x}#item{list-style-type:own}",
        "@counter-style own{system:cyclic;symbols:y}#item{list-style-type:own}",
    ),
    (
        "#hover{counter-increment:n}#hover::after{content:counter(n)}",
        "#hover{counter-increment:n 4}#hover::after{content:counter(n)}",
    ),
    (
        "@property --p{syntax:'<length>';inherits:false;initial-value:30px}#part{width:var(--p)}",
        "@property --p{syntax:'<length>';inherits:false;initial-value:60px}#part{width:var(--p)}",
    ),
    (
        "#flex{container-type:inline-size}@container (min-width:1px){#part{color:red}}",
        "#flex{container-type:inline-size}@container (min-width:1px){#part{width:80px}}",
    ),
    (
        "@scope (#block){b{color:red}}",
        "@scope (#block){b{font-size:30px}}",
    ),
    (
        "#block{& b{color:red}padding:2px}",
        "#block{@media screen{padding:5px}& b{color:lime}}",
    ),
    ("#stack{display:none}", "#stack{display:inline-block}"),
    (
        "#hides>div{display:block!important}",
        "#hides>div{display:flex!important}",
    ),
    ("body{direction:rtl}", "body{writing-mode:vertical-rl}"),
    ("body{background:#ff0}", "html{overflow:hidden}"),
    ("#loose{left:0;z-index:3}", "#loose{position:static}"),
    ("#stack{opacity:0.5}", "#stack{transform:scale(0.5)}"),
    ("b{color:red}/*", "b{color:lime}}#part{width:90px}#block{"),
];

/// A sheet that a script changes, told apart by the way its rules reach the engine. `open` makes a
/// page that has the rules from the start, and `write` puts others in the place of the old ones.
struct Sheet {
    name: &'static str,
    open: fn(rules: &str, body: &str) -> DomHandle,
    write: fn(dom: &DomHandle, old: &str, rules: &str),
}

const SHEETS: [Sheet; 4] = [
    Sheet {
        name: "style",
        open: open_style,
        write: |dom, _, rules| write(dom, &format!("{RULES}{rules}")),
    },
    Sheet {
        name: "adopted",
        open: open_adopted,
        write: write_adopted,
    },
    Sheet {
        name: "linked",
        open: open_linked,
        write: write_linked,
    },
    Sheet {
        name: "linked and edited before",
        open: open_edited_link,
        write: write_linked,
    },
];

/// Changes of elements that no changed rule matches, each marked in its own way. The first needs a
/// layout, which is still due when the next ones look for marks that are there already.
const EDITS: [(&str, &str, &str); 4] = [
    ("hover", "style", "color:red;width:120px"),
    ("before", "style", "color:lime"),
    ("block", "class", "tint"),
    ("letter", "text", "other words"),
];

fn page(css: &str) -> DomHandle {
    laid_out(&format!("<!doctype html><style>{css}</style>{BODY}"))
}

fn write(dom: &DomHandle, css: &str) {
    let style = query_selector_id(dom, "style");
    assert!(dom.set_node_text(dom.child_ids(style)[0], css));
}

fn open_style(rules: &str, body: &str) -> DomHandle {
    laid_out(&format!(
        "<!doctype html><style>{RULES}{rules}</style>{body}"
    ))
}

/// A page only sees an adopted sheet as a list, but it reaches the cascade as the text of a style
/// element behind the other content.
fn open_adopted(rules: &str, body: &str) -> DomHandle {
    let dom = open_style("", body);
    let mirror = dom.create_element("style");
    assert!(dom.set_attribute(mirror, "data-ks-adopted", ""));
    assert!(dom.set_node_text(mirror, &format!("i{{}}{rules}")));
    assert!(dom.append_child_node(query_selector_id(&dom, "body"), mirror));
    dom.resolve_layout();
    dom
}

fn write_adopted(dom: &DomHandle, old: &str, rules: &str) {
    let mirror = query_selector_id(dom, "style[data-ks-adopted]");
    let is_written = match rules.strip_prefix(old) {
        Some(added) => dom.append_node_text(dom.child_ids(mirror)[0], added),
        None => dom.set_node_text(mirror, &format!("i{{}}{rules}")),
    };
    assert!(is_written);
}

fn open_linked(rules: &str, body: &str) -> DomHandle {
    let html =
        format!("<!doctype html><style>{RULES}</style><link rel=stylesheet href=/a.css>{body}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(SIZE, SIZE);
    let css = format!("i{{}}{rules}");
    assert!(dom.deliver_resource(1, css.into_bytes()));
    dom.resolve_layout();
    dom
}

fn open_edited_link(rules: &str, body: &str) -> DomHandle {
    let dom = open_linked(rules, body);
    assert!(dom.set_linked_rules(query_selector_id(&dom, "link"), linked_rules(rules)));
    dom.resolve_layout();
    dom
}

fn linked_rules(rule: &str) -> Vec<String> {
    let rules = ["i{}", rule].into_iter();
    let rules = rules.filter(|rule| !rule.is_empty());
    rules.map(str::to_owned).collect()
}

/// Like the page does it: the one rule that changed, or all of them if the engine has none yet.
/// The sheets here have one rule besides the first.
fn write_linked(dom: &DomHandle, old: &str, rule: &str) {
    let link = query_selector_id(dom, "link");
    let changed = linked_rules(rule).into_iter().nth(1);
    let is_written = dom.splice_linked_rule(link, 1, u32::from(!old.is_empty()), changed)
        || dom.set_linked_rules(link, linked_rules(rule));
    assert!(is_written);
}

fn edit(dom: &DomHandle, (id, name, value): (&str, &str, &str)) {
    let node = query_selector_id(dom, &format!("#{id}"));
    let is_edited = match name {
        "text" => dom.set_node_text(dom.child_ids(node)[0], value),
        _ => dom.set_attribute(node, name, value),
    };
    assert!(is_edited, "{id} {name}={value}");
}

fn edited_body(edits: &[(&str, &str, &str)]) -> String {
    let mut body = BODY.to_owned();
    for (id, name, value) in edits {
        body = match *name {
            "text" => body.replace(&format!("id={id}>{id}<"), &format!("id={id}>{value}<")),
            _ => body.replace(&format!("id={id}>"), &format!("id={id} {name}='{value}'>")),
        };
    }
    body
}

/// Computed colors only need styles. A read of them leaves the layout for later, unlike the reads
/// of geometry that most tests make.
fn colors(dom: &DomHandle) -> Vec<Option<String>> {
    let mut found = Vec::new();
    for id in ["part", "hover", "before", "block", "child", "letter"] {
        let node = query_selector_id(dom, &format!("#{id}"));
        for property in ["color", "background-color"] {
            found.push(dom.computed_style_value(node, property));
        }
    }
    found
}

/// What is wrong after `old` became `new` and then all edits were made, with a read between them.
/// `reads_rules` adds a read before the first edit, so that the rules are restyled on their own.
fn failures_of_edits(sheet: &Sheet, (old, new): (&str, &str), reads_rules: bool) -> Vec<String> {
    let case = format!("{}: '{old}' to '{new}', {reads_rules}", sheet.name);
    let mut failures = Vec::new();
    let live = (sheet.open)(old, BODY);
    (sheet.write)(&live, old, new);
    if reads_rules && colors(&live) != colors(&(sheet.open)(new, BODY)) {
        failures.push(format!("{case}: rules"));
    }
    for (index, change) in EDITS.into_iter().enumerate() {
        edit(&live, change);
        let fresh = (sheet.open)(new, &edited_body(&EDITS[..=index]));
        if colors(&live) != colors(&fresh) {
            failures.push(format!("{case}: {change:?}"));
        }
    }
    live.resolve_layout();
    let fresh = view(&(sheet.open)(new, &edited_body(&EDITS)));
    let parts = differences(&live, &fresh);
    failures.extend(parts.into_iter().map(|part| format!("{case}: {part}")));
    failures
}

fn assert_edits_work_after(first: &str, second: &str) {
    let mut failures = Vec::new();
    for sheet in &SHEETS {
        for rules in [("", first), (first, ""), (first, second)] {
            failures.extend(failures_of_edits(sheet, rules, true));
            failures.extend(failures_of_edits(sheet, rules, false));
        }
    }
    assert_eq!(failures, [""; 0]);
}

#[test]
fn edits_after_a_rule_change_reach_the_page() {
    assert_edits_work_after(
        "#part{width:90px;color:red}",
        "#part{width:70px;color:lime}",
    );
}

/// A font face matches no element, so only the restyle of the whole page leaves marks. Those have
/// to go as well, or they hide every edit after the first.
#[test]
fn edits_after_a_restyle_of_the_whole_page_reach_it() {
    assert_edits_work_after(
        "@font-face{font-family:near;src:url(/near.woff2)}",
        "@font-face{font-family:far;src:url(/far.woff2)}",
    );
}

#[test]
fn every_kind_of_rule_matches_a_fresh_page() {
    let mut failures = Vec::new();
    let places: [fn(&str) -> String; 2] = [
        |rule| format!("{RULES}{rule}"),
        |rule| format!("i{{}}{rule}\n{RULES}"),
    ];
    for (place, css) in places.into_iter().enumerate() {
        let plain = view(&page(&css("")));
        for (first, second) in KINDS {
            // An unclosed rule or comment would take the rest of the sheet along, on both pages.
            // That leaves nothing to compare the rule against.
            if place == 1 && first.ends_with("/*") {
                continue;
            }
            let live = page(&css(""));
            let [with_first, with_second] = [first, second].map(|rule| view(&page(&css(rule))));
            for (step, rule, fresh) in [
                ("added", first, &with_first),
                ("removed", "", &plain),
                ("added again", first, &with_first),
                ("replaced by", second, &with_second),
                ("removed", "", &plain),
            ] {
                write(&live, &css(rule));
                live.resolve_layout();
                for part in differences(&live, fresh) {
                    failures.push(format!("{first} in place {place}, {step} {rule}: {part}"));
                }
            }
        }
    }
    assert_eq!(failures, [""; 0]);
}

#[test]
fn a_rule_costs_as_much_in_a_large_page_as_in_a_small_one() {
    for elements in [500, 2_000] {
        let body: String = (0..elements)
            .map(|index| format!("<div class=c{index}>text</div>"))
            .collect();
        let dom = laid_out(&format!("<!doctype html><style>i{{}}</style>{body}"));
        let mut css = String::from("i{}");
        for (rule, layouts) in [
            (".missing{height:9px}", 0),
            (".c7{color:red}", 0),
            (".c9{height:40px}", 1),
            ("@keyframes unused{to{color:red}}.c11{height:40px}", 1),
            (".c13::before{content:'x'}", 1),
        ] {
            css.push_str(rule);
            for (step, text) in [("added", css.as_str()), ("removed", "i{}")] {
                let before = FLUSH_VISITS.get();
                let count = passes(|| {
                    write(&dom, text);
                    dom.resolve_layout();
                });
                let visits = FLUSH_VISITS.get() - before;
                let misses = dom.doc.borrow().layout.last_cache_misses();
                let case = format!("{step} {rule} among {elements} elements");
                assert_eq!(count, layouts, "layouts, {case}");
                assert!(visits <= 12, "{visits} restyled elements, {case}");
                assert!(count == 0 || misses <= 12, "{misses} boxes, {case}");
            }
            css.truncate(3);
        }
    }
}

#[test]
fn an_outline_rule_through_a_scope_costs_no_layout() {
    let added = format!("{RULES}@scope (#block){{b{{outline:2px solid red}}}}");
    let live = page(RULES);
    for (step, text) in [("added", added.as_str()), ("removed", RULES)] {
        let count = passes(|| {
            write(&live, text);
            live.resolve_layout();
        });
        assert_eq!(count, 0, "layouts, {step} outline rule");
    }
    assert_eq!(differences(&live, &view(&page(RULES))), [""; 0]);
}

#[test]
fn rules_that_build_boxes_or_change_markers_match_a_fresh_page() {
    let rules = [
        ("display", "#stack{display:inline-block}"),
        ("before", "#hover::before{content:'new'}"),
        (
            "counter style",
            "@counter-style own{system:cyclic;symbols:x}#item{list-style-type:own}",
        ),
    ];
    let plain = view(&page(RULES));
    for (name, rule) in rules {
        let live = page(RULES);
        let css = format!("{RULES}{rule}");
        write(&live, &css);
        live.resolve_layout();
        assert_eq!(
            differences(&live, &view(&page(&css))),
            [""; 0],
            "added {name}"
        );
        write(&live, RULES);
        live.resolve_layout();
        assert_eq!(differences(&live, &plain), [""; 0], "removed {name}");
    }
}

#[test]
fn an_attribute_that_a_pending_rule_shows_is_up_to_date() {
    let rule = "#part::after{content:attr(title)}";
    let live = page(RULES);
    write(&live, &format!("{RULES}{rule}"));
    let part = query_selector_id(&live, "#part");
    assert!(live.set_attribute(part, "title", "shown"));
    live.resolve_layout();
    let body = BODY.replace("id=part>", "id=part title=shown>");
    let fresh = laid_out(&format!(
        "<!doctype html><style>{RULES}{rule}</style>{body}"
    ));
    assert_eq!(differences(&live, &view(&fresh)), [""; 0]);
}

#[test]
fn a_removed_style_element_leaves_nothing_behind_for_the_next_change() {
    let plain = page(RULES);
    let color = |dom: &DomHandle| {
        let cell = query_selector_id(dom, "#cell");
        assert!(dom.set_attribute(cell, "style", "color:red"));
        dom.resolve_layout();
    };
    color(&plain);
    let plain = view(&plain);
    for rule in [
        "#part{width:90px}",
        "#item::marker{color:red}",
        "#inline{background:red}",
        "#hover::before{content:'new'}",
        "@counter-style square{system:cyclic;symbols:x}",
    ] {
        let live = page(RULES);
        let style = live.create_element("style");
        assert!(live.set_node_text(style, rule));
        assert!(live.append_child_node(query_selector_id(&live, "body"), style));
        live.resolve_layout();
        assert!(live.remove_node(style));
        color(&live);
        assert_eq!(differences(&live, &plain), [""; 0], "{rule}");
    }
}

#[test]
fn a_style_element_that_comes_or_goes_costs_what_its_rules_change() {
    for (rule, layouts) in [
        (".missing{height:9px}", 0),
        ("#part{color:red}", 0),
        ("#part{height:40px}", 1),
    ] {
        let live = page(RULES);
        let style = live.create_element("style");
        assert!(live.set_node_text(style, rule));
        let body = query_selector_id(&live, "body");
        let added = passes(|| {
            assert!(live.append_child_node(body, style));
            live.resolve_layout();
        });
        assert_eq!(added, layouts, "added {rule}");
        let fresh = view(&page(&format!("{RULES}{rule}")));
        assert_eq!(differences(&live, &fresh), [""; 0], "added {rule}");
        let removed = passes(|| {
            assert!(live.remove_node(style));
            live.resolve_layout();
        });
        assert_eq!(removed, layouts, "removed {rule}");
        assert_eq!(
            differences(&live, &view(&page(RULES))),
            [""; 0],
            "removed {rule}"
        );
    }
}

#[test]
fn a_style_element_that_the_page_shows_shows_its_new_text() {
    let css = |rule: &str| format!("{RULES}head,style{{display:block}}{rule}");
    let live = page(&css(""));
    write(&live, &css("#part{width:90px}"));
    live.resolve_layout();
    let fresh = page(&css("#part{width:90px}"));
    assert_eq!(differences(&live, &view(&fresh)), [""; 0]);
}
