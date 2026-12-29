// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A counter style name means the rule of the tree whose styles use it, or of the nearest tree
//! around that one. The letters tell where a rule is: `D` in the document, `S` in a shadow tree.

use markup5ever::LocalName;
use wave_dom::{Document, NodeId};

use crate::box_builder::build_box_tree;
use crate::box_tree::BoxTree;
use crate::BoxId;

const DOCUMENT_RULES: &str = "<style>\
    @counter-style x { system: cyclic; symbols: D; suffix: ''; }\
    @counter-style outer { system: extends x; prefix: 'o'; }\
    @counter-style short { system: fixed; symbols: F; suffix: ''; fallback: x; }\
    .item { display: list-item; }</style>";
const SHADOW_RULES: &str = "\
    @counter-style x { system: cyclic; symbols: S; suffix: ''; }\
    @counter-style own { system: extends outer; suffix: 'w'; }\
    .item { display: list-item; }";

fn page(body: &str) -> Document {
    let mut doc = Document::from_html(&format!(
        "<!doctype html><html><head>{DOCUMENT_RULES}</head><body>{body}</body></html>"
    ));
    doc.resolve_styles();
    doc
}

/// The markup of a host with `attrs` and light `children`. Its shadow tree has the rules above and
/// `css`, and the content `html`.
fn host(attrs: &str, css: &str, html: &str, children: &str) -> String {
    format!(
        "<div {attrs}><template shadowrootmode=open><style id=sheet>{SHADOW_RULES}{css}</style>\
         {html}</template>{children}</div>"
    )
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    let name = LocalName::from("id");
    let mut nodes = doc.iter_nodes().map(|(node, _)| node);
    let node = nodes.find(|&node| doc.attr(node, &name) == Some(id));
    node.expect("element with the id")
}

fn box_of(tree: &BoxTree, node: NodeId) -> BoxId {
    let mut stack = vec![tree.root().expect("root box")];
    while let Some(id) = stack.pop() {
        if tree.get(id).is_some_and(|item| item.node_id == Some(node)) {
            return id;
        }
        stack.extend(tree.children(id));
    }
    panic!("the element has no box");
}

/// The text that the element `id` shows besides its content: its marker and its pseudo-elements.
/// Boxes of other elements and of page text have a node, and are left out.
fn generated(doc: &Document, id: &str) -> String {
    let tree = build_box_tree(doc);
    let mut text = String::new();
    let mut stack = vec![box_of(&tree, by_id(doc, id))];
    while let Some(current) = stack.pop() {
        let item = tree.get(current).expect("linked box");
        text.push_str(tree.synthetic_text_of(current, item).unwrap_or(""));
        let is_generated = |&id: &BoxId| tree.get(id).is_some_and(|item| item.node_id.is_none());
        let children: Vec<BoxId> = tree.children(current).filter(is_generated).collect();
        stack.extend(children.into_iter().rev());
    }
    text
}

fn assert_generated(doc: &Document, expected: &[(&str, &str)]) {
    for &(id, text) in expected {
        assert_eq!(generated(doc, id), text, "{id}");
    }
}

#[test]
fn a_name_means_the_nearest_rule_around_its_use() {
    let nested = "<div><template shadowrootmode=open><style>.item { display: list-item; }</style>\
         <p class=item id=deep style='list-style-type:x'>a</p></template></div>";
    let inside = format!(
        "<p class=item id=inside style='list-style-type:x'>a</p>\
         <p class=item id=through style='list-style-type:outer'>a</p>\
         <p class=item id=extended style='list-style-type:own'>a</p>{nested}"
    );
    let doc = page(&format!(
        "<p class=item id=before style='list-style-type:x'>a</p>{}\
         <p class=item id=after style='list-style-type:own'>a</p>",
        host("", "", &inside, "")
    ));
    assert_generated(
        &doc,
        &[
            ("before", "D"),
            ("inside", "S"),
            ("deep", "S"),
            ("through", "oD"),
            ("extended", "oDw"),
            ("after", "2. "),
        ],
    );
}

#[test]
fn a_fallback_is_looked_up_from_the_rule_that_names_it() {
    let list = "<ol start=2 style='list-style-type:short'><li id=item>a</li></ol>";
    let doc = page(&host("", "", list, ""));
    assert_generated(&doc, &[("item", "D")]);
}

#[test]
fn an_inherited_name_belongs_to_the_tree_of_its_declaration() {
    let heir = |id: &str| format!("<p class=item id={id}>a</p>");
    let from_document = format!(
        "{}<p class=item id=keyword style='list-style-type:inherit'>a</p>",
        heir("heir")
    );
    let from_shadow = format!("{}<slot></slot>", heir("host-heir"));
    let doc = page(&format!(
        "{}{}{}",
        host("style='list-style-type:x'", "", &from_document, ""),
        host(
            "",
            ":host { list-style-type: x; }",
            &from_shadow,
            &heir("slot-heir"),
        ),
        host(
            "style='list-style-type:x'",
            ":host { color: red !important; list-style-type: x; }",
            &heir("overridden"),
            "",
        ),
    ));
    assert_generated(
        &doc,
        &[
            ("heir", "D"),
            ("keyword", "D"),
            ("host-heir", "S"),
            ("slot-heir", "S"),
            ("overridden", "D"),
        ],
    );
}

#[test]
fn a_shadow_rule_for_an_outer_element_uses_the_names_of_the_shadow_tree() {
    let css = "::slotted(.styled) { list-style-type: x; }\
         :host::before, ::slotted(b)::before, i::before { content: counter(n, x); }";
    let doc = page(&host(
        "id=host",
        css,
        "<slot></slot><i id=inner></i>",
        "<p class='item styled' id=slotted>a</p><b id=content></b>",
    ));
    assert_generated(
        &doc,
        &[
            ("slotted", "S"),
            ("content", "S"),
            ("inner", "S"),
            ("host", "S"),
        ],
    );
}

#[test]
fn a_changed_shadow_sheet_gives_its_names_a_new_meaning() {
    let item = "<p class=item id=item style='list-style-type:x'>a</p>";
    let mut doc = page(&host("", "", item, ""));
    assert_generated(&doc, &[("item", "S")]);
    let sheet = by_id(&doc, "sheet");
    let text = doc.last_child(sheet).expect("style text");
    let changed = SHADOW_RULES.replace("symbols: S", "symbols: T");
    for (css, expected) in [
        (changed.as_str(), "T"),
        (".item { display: list-item; }", "D"),
    ] {
        assert!(doc.set_text(text, css));
        doc.resolve_styles();
        assert_generated(&doc, &[("item", expected)]);
    }
}

#[test]
fn symbols_define_a_style_in_place() {
    let list = |start: i32, style: &str| {
        format!(
            "<ol start={start} style=\"list-style-type:symbols({style})\"><li id=item>a</li></ol>"
        )
    };
    for (start, style, expected) in [
        (3, "'*'", "*** "),
        (4, "cyclic 'p' 'q'", "q "),
        (2, "fixed 'p' 'q'", "q "),
        (3, "fixed 'p' 'q'", "3 "),
        (3, "alphabetic 'p' 'q'", "pp "),
        (-2, "numeric 'p' 'q'", "-qp "),
    ] {
        let doc = page(&list(start, style));
        assert_eq!(generated(&doc, "item"), expected, "{start} {style}");
    }
    let doc = page(
        "<style>#item { counter-reset: n 2; }\
         #item::before { content: counter(n, symbols(cyclic 'p' 'q')) counters(n, '/', x); }\
         </style><p id=item>a</p>",
    );
    assert_generated(&doc, &[("item", "qD")]);
}

#[test]
fn a_list_item_that_is_a_pseudo_element_takes_every_kind_of_style() {
    for (style, expected) in [
        ("x", "Db"),
        ("undefined", "1. b"),
        ("'>> '", ">> b"),
        ("symbols('*')", "* b"),
        ("none", "b"),
    ] {
        let doc = page(&format!(
            "<style>#item::before {{ content: 'b'; display: list-item; list-style-type: {style}; }}\
             </style><p id=item>a</p>"
        ));
        assert_eq!(generated(&doc, "item"), expected, "{style}");
    }
}
