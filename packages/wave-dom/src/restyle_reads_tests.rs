// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A style resolution reads the elements that changed and those around them. One that reads the
//! page makes a hover cost as much as the page is long.

use markup5ever::LocalName;

use super::{Damage, Document, NamespaceId, NodeId, ShadowRootMode, LINK_READS, NODE_STYLE_DIRTY};

const ROW: &str = "<p><b>b</b><i style='margin:1px'>i</i><u>u</u></p>";
const ELEMENTS_PER_ROW: usize = 4;

/// A page that was laid out, which is what takes the marks of its new nodes. Whatever its size, the
/// boxes that change have the same ones around them.
fn page(rules: &str, elements: usize) -> (Document, NodeId) {
    let rows = ROW.repeat(elements / ELEMENTS_PER_ROW);
    let mut doc = Document::from_html(&format!(
        "<!doctype html><style>{rules}</style><body><div><a id=box>box</a><a>other</a></div>\
         <div>{rows}</div></body>"
    ));
    doc.resolve_styles();
    settle(&mut doc);
    let found = doc.query_selector_all(doc.root(), "#box");
    let node = found.expect("valid selector")[0];
    (doc, node)
}

fn settle(doc: &mut Document) -> Damage {
    doc.clear_all_layout_dirty();
    doc.take_damage()
}

fn set(doc: &mut Document, node: NodeId, name: &str, value: &str) {
    assert!(doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value));
}

/// The attributes that change in turn. The first is none, but tells whether the pointer is over
/// the box.
const CHANGES: [(&str, Option<&str>); 7] = [
    (":hover", Some("")),
    (":hover", None),
    ("class", Some("hot")),
    ("class", Some("moved")),
    ("style", Some("color:blue")),
    ("style", Some("filter:blur(1px)")),
    ("style", None),
];

fn change(doc: &mut Document, node: NodeId, name: &str, value: Option<&str>) {
    match (name, value) {
        (":hover", value) => assert!(doc.set_hover_node(value.map(|_| node))),
        (name, Some(value)) => set(doc, node, name, value),
        (name, None) => {
            assert!(doc.remove_attr(node, &LocalName::from(name), NamespaceId::None));
        }
    }
}

fn reads_per_change(elements: usize) -> Vec<usize> {
    let rules = "#box:hover,.hot{color:red}.moved{transform:rotate(1deg)}";
    let (mut doc, node) = page(rules, elements);
    let reads = CHANGES.map(|(name, value)| {
        let before = LINK_READS.get();
        change(&mut doc, node, name, value);
        doc.resolve_styles();
        let reads = LINK_READS.get() - before;
        settle(&mut doc);
        reads
    });
    reads.to_vec()
}

#[test]
fn a_change_of_one_element_reads_the_same_nodes_on_any_page() {
    let small = reads_per_change(2_000);
    assert!(!small.contains(&0), "{small:?}");
    assert_eq!(small, reads_per_change(8_000));
}

fn reads_of(run: impl FnOnce()) -> usize {
    let before = LINK_READS.get();
    run();
    LINK_READS.get() - before
}

#[test]
fn a_parse_looks_for_shadow_roots_only_in_a_page_with_templates() {
    let rows = 1_000;
    let [without, with] = ["", "<template></template>"].map(|template| {
        let html = format!(
            "<!doctype html><body>{template}{}",
            "<p>text</p>".repeat(rows)
        );
        reads_of(|| {
            Document::from_html(&html);
        })
    });
    assert!(without + rows < with, "{without} and {with} reads");
}

#[test]
fn a_sheet_that_restyles_the_whole_page_looks_for_none_of_its_elements() {
    let elements = 2_000;
    let (mut doc, _) = page("a:hover{color:red}", elements);
    let mut restyle = |css: Option<&str>| {
        let reads = reads_of(|| {
            match css {
                Some(css) => doc.add_author_stylesheet(css),
                None => doc.request_full_restyle(),
            }
            doc.resolve_styles();
        });
        settle(&mut doc);
        reads
    };
    let [_, whole, with_sheet] = [None, None, Some(".unused{color:red}")].map(&mut restyle);
    // Each element is matched against the new rule, which reads it once.
    assert!(with_sheet < whole + 2 * elements, "{whole} -> {with_sheet}");
}

#[test]
fn a_new_class_walks_the_siblings_no_more_often_than_a_hover() {
    let reads = |siblings: usize| {
        let rows = "<a>row</a>".repeat(siblings);
        let mut doc = Document::from_html(&format!(
            "<!doctype html><style>#box:hover,.hot{{color:red}}</style>\
             <body><div>{rows}<a id=box>box</a></div></body>"
        ));
        doc.resolve_styles();
        settle(&mut doc);
        let found = doc.query_selector_all(doc.root(), "#box");
        let node = found.expect("valid selector")[0];
        [
            (":hover", Some("")),
            (":hover", None),
            ("class", Some("hot")),
        ]
        .map(|(name, value)| {
            let before = LINK_READS.get();
            change(&mut doc, node, name, value);
            doc.resolve_styles();
            let reads = LINK_READS.get() - before;
            settle(&mut doc);
            reads
        })
    };
    let (few, many) = (reads(100), reads(1_100));
    let [hover, leave, class] = [0, 1, 2].map(|index| many[index] - few[index]);
    assert!(hover >= 1_000, "the siblings are read to find the box");
    assert_eq!([leave, class], [hover; 2]);
}

/// Frameworks write `value` again for each letter. A mark makes the next restyle look at all
/// siblings of the field and of everything around it.
#[test]
fn a_shown_text_marks_its_field_only_if_a_style_reads_it() {
    for (rules, shadow_rules, style, is_read) in [
        (
            "input,.value,[name]{color:red}",
            ":host{color:red}",
            "",
            false,
        ),
        ("[value=b]{color:red}", "", "", true),
        ("p:not(:has([value=b])){color:red}", "", "", true),
        ("i::after{content:attr(value)}", "", "", true),
        ("", ":host([value=b]){color:red}", "", true),
        ("", "", "width:attr(value px)", true),
    ] {
        let mut doc = Document::from_html(&format!(
            "<!doctype html><style>{rules}</style><div id=host></div>\
             <input id=field value=a style='{style}'>"
        ));
        let [host, field] = ["host", "field"].map(|id| doc.get_element_by_id(id).expect(id));
        let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
        doc.add_shadow_stylesheet(shadow.expect("a shadow root"), shadow_rules);
        for value in [Some("b"), None] {
            doc.resolve_styles();
            settle(&mut doc);
            change(&mut doc, field, "value", value);
            let flags = doc.links(field).expect("the field").flags();
            let is_marked = flags & NODE_STYLE_DIRTY != 0;
            let case = format!("{rules} {shadow_rules} {style}, value: {value:?}");
            assert_eq!(is_marked, is_read, "{case}");
            assert_eq!(settle(&mut doc).contains(Damage::STYLE), is_read, "{case}");
            assert_eq!(doc.take_changed_fields(), [field], "{case}");
        }
    }
}

#[test]
fn a_shadow_tree_elsewhere_adds_no_walk_of_the_page() {
    let [small, large] = [2_000, 8_000].map(|elements| {
        let (mut doc, node) = page("a:hover{color:red}", elements);
        let parent = |doc: &Document, node| doc.links(node).and_then(|links| links.parent);
        let around = parent(&doc, node).expect("a box around the links");
        let body = parent(&doc, around).expect("a body");
        let [host, slot] = ["div", "slot"]
            .map(|name| doc.create_element(LocalName::from(name), NamespaceId::Html, None));
        assert!(doc.append_child(body, host));
        let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
        assert!(doc.append_child(shadow.expect("a shadow root"), slot));
        // The pointer comes from the other link, so that the next hover changes nothing around
        // the two. A page without any hover would have all of its ancestors restyled.
        assert!(doc.set_hover_node(doc.last_child(around)));
        doc.resolve_styles();
        settle(&mut doc);
        let before = LINK_READS.get();
        assert!(doc.set_hover_node(node));
        doc.flush_slot_assignments();
        doc.resolve_styles();
        LINK_READS.get() - before
    });
    assert_eq!(small, large);
}

#[test]
fn an_element_that_starts_or_stops_to_contain_fixed_boxes_needs_a_layout() {
    for (declaration, contains) in [
        ("transform:rotate(1deg)", true),
        ("translate:1px", true),
        ("filter:blur(1px)", true),
        ("backdrop-filter:blur(1px)", true),
        ("perspective:9px", true),
        ("contain:paint", true),
        ("will-change:transform", true),
        ("color:red", false),
        ("background:red", false),
    ] {
        // Hovering marks no box for layout, as a new attribute would. So a mark has to come from
        // the styles.
        let (mut doc, node) = page(&format!("#box:hover{{{declaration}}}"), ELEMENTS_PER_ROW);
        for hovered in [Some(node), None] {
            assert!(doc.set_hover_node(hovered), "{declaration}");
            doc.resolve_styles();
            let case = format!("{declaration}, hovered: {}", hovered.is_some());
            assert_eq!(doc.is_layout_dirty(node), contains, "{case}");
            assert_eq!(
                settle(&mut doc).contains(Damage::LAYOUT),
                contains,
                "{case}"
            );
        }
    }
}

#[test]
fn a_style_attribute_is_parsed_wherever_it_was_set() {
    let (mut doc, node) = page("", ELEMENTS_PER_ROW);
    let is_parsed = |doc: &Document, node| {
        let element = doc.element(node).expect("an element");
        element.inline_style().is_some()
    };
    set(&mut doc, node, "style", "color:red");
    let copy = doc.deep_clone_node(node);
    let detached = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    assert!(doc.set_inner_html(detached, "<i style='color:red'>i</i>"));
    let inner = doc.children(detached)[0];
    assert!(![node, copy, inner]
        .iter()
        .any(|&node| is_parsed(&doc, node)));
    doc.resolve_styles();
    assert!([node, copy, inner]
        .iter()
        .all(|&node| is_parsed(&doc, node)));
    set(&mut doc, node, "style", "color:blue");
    assert!(!is_parsed(&doc, node), "a new value waits for the next one");
    doc.resolve_styles();
    assert!(is_parsed(&doc, node));
}
