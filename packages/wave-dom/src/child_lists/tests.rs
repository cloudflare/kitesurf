// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::{local_name, LocalName};
use style::color::AbsoluteColor;
use stylo_dom::ElementState;

use super::LastIndex;
use crate::flat_tree::flat_children;
use crate::stylo_bridge::{computed_style, reset_restyle_count, restyle_count};
use crate::{Document, NamespaceId, NodeId, ShadowRootMode, LINK_READS};

fn sand_color(doc: &Document, node: NodeId) -> Option<String> {
    let style = doc.style_id(node)?;
    doc.styles().pool.serialize_property(style, "color")
}

fn create(doc: &mut Document, tag: &str) -> NodeId {
    doc.create_element(LocalName::from(tag), NamespaceId::Html, None)
}

fn list(css: &str, rows: usize) -> (Document, NodeId) {
    let rows = "<li>x</li>".repeat(rows);
    let mut doc = Document::from_html(&format!(
        "<!doctype html><style>{css}</style><ul id=list>{rows}</ul>"
    ));
    doc.resolve_styles();
    let list = doc.get_element_by_id("list").expect("the list");
    (doc, list)
}

/// The nodes read by `change` and by settling its notes, and the elements styled after it. The walk
/// of the style resolution itself is not in there: it always looks at all children of a parent.
fn cost(doc: &mut Document, change: impl FnOnce(&mut Document)) -> (usize, usize) {
    let before = LINK_READS.get();
    change(doc);
    doc.settle_child_lists();
    let reads = LINK_READS.get() - before;
    reset_restyle_count();
    doc.resolve_styles();
    (reads, restyle_count())
}

fn append(doc: &mut Document, list: NodeId) {
    let row = create(doc, "li");
    assert!(doc.append_child(list, row));
}

#[test]
fn an_append_costs_the_same_in_a_longer_list() {
    for selector in [
        "li:nth-child(even)",
        "li:nth-child(2 of li)",
        "li:nth-of-type(3n)",
        "li:first-child",
        "li:last-child",
        "li:only-child",
        "li:not(:last-child)",
        "li:nth-last-child(2)",
        "li:nth-last-child(-n + 3)",
        "li:nth-last-child(n + 3) ~ li",
        "li + li",
        "li:first-child ~ li",
        "ul:empty",
    ] {
        let costs = [1000, 4000].map(|rows| {
            let (mut doc, list) = list(&format!("{selector}{{color:red}}"), rows);
            cost(&mut doc, |doc| append(doc, list))
        });
        assert_eq!(costs[0], costs[1], "{selector}");
        let (reads, styled) = costs[0];
        assert!(reads < 200, "{selector} reads {reads} nodes");
        assert!(styled <= 8, "{selector} styles {styled} elements");
    }
}

/// The list looks again at its own style, as `:has()` is in front of the subject. If that stays
/// the same, nothing in the list is laid out again.
#[test]
fn an_append_that_changes_no_style_leaves_the_list_laid_out() {
    let css = "ul:has(> .on) b{color:red} ul:has(> .on){width:9px}";
    let (mut doc, list) = list(css, 3);
    doc.clear_all_layout_dirty();
    append(&mut doc, list);
    doc.settle_child_lists();
    doc.resolve_styles();
    assert!(!doc.is_layout_dirty(list));

    let row = create(&mut doc, "li");
    doc.set_attr(row, local_name!("class"), NamespaceId::None, None, "on");
    assert!(doc.append_child(list, row));
    doc.settle_child_lists();
    doc.resolve_styles();
    assert!(doc.is_layout_dirty(list));
}

/// The body restyles itself for a `:has()` rule on every child it gains. Only a style that comes
/// out another one lays the page out again.
#[test]
fn a_body_has_restyle_lays_the_page_out_only_for_a_style_change() {
    let css = "body:has(.x) :is(#y){color:red} body:has(.x){padding:9px}";
    let mut doc = Document::from_html(&format!(
        "<!doctype html><style>{css}</style><body><div id=y></div>"
    ));
    doc.resolve_styles();
    let body = doc
        .query_selector(doc.root(), "body")
        .expect("a valid selector")
        .expect("the body");
    doc.clear_all_layout_dirty();
    let paragraph = create(&mut doc, "p");
    assert!(doc.append_child(body, paragraph));
    doc.settle_child_lists();
    doc.resolve_styles();
    assert!(!doc.is_layout_dirty(body));

    let span = create(&mut doc, "span");
    doc.set_attr(span, local_name!("class"), NamespaceId::None, None, "x");
    assert!(doc.append_child(body, span));
    doc.settle_child_lists();
    doc.resolve_styles();
    assert!(doc.is_layout_dirty(body));
}

/// These have to look at every sibling for the types, but only the last ones can match otherwise.
/// The rows before them keep their styles.
#[test]
fn an_append_restyles_only_the_last_of_a_type() {
    for selector in ["li:last-of-type", "li:nth-last-of-type(2)"] {
        let styled = [1000, 4000].map(|rows| {
            let (mut doc, list) = list(&format!("{selector}{{color:red}}"), rows);
            cost(&mut doc, |doc| append(doc, list)).1
        });
        assert_eq!(styled[0], styled[1], "{selector}");
        assert!(styled[0] <= 8, "{selector} styles {} elements", styled[0]);
    }
}

#[test]
fn many_changes_before_a_flush_count_the_rows_once() {
    const CHANGES: usize = 200;
    type Change = fn(&mut Document, NodeId, usize);
    let appends: Change = |doc, list, _| append(doc, list);
    let prepends: Change = |doc, list, _| {
        let row = create(doc, "li");
        let first = doc.links(list).and_then(|links| links.first_child());
        assert!(doc.insert_before(first.expect("a row"), row));
    };
    let removals: Change = |doc, list, _| {
        let first = doc.links(list).and_then(|links| links.first_child());
        doc.remove_node(first.expect("a row"));
    };
    let scattered: Change = |doc, list, step| {
        let mut row = doc.last_child(list).expect("a row");
        for _ in 0..step % 7 {
            row = doc.prev_sibling(row).expect("a row");
        }
        let new = create(doc, "li");
        assert!(doc.insert_before(row, new));
    };
    let css = "li:nth-child(even),li:nth-last-child(2){color:red}";
    for change in [appends, prepends, removals, scattered] {
        let [short, long] = [1000, 4000].map(|rows| {
            let (mut doc, list) = list(css, rows);
            let (reads, styled) = cost(&mut doc, |doc| {
                (0..CHANGES).for_each(|step| change(doc, list, step));
            });
            assert!(styled <= rows + CHANGES + 8, "styles {styled} elements");
            reads
        });
        assert!(long <= short + 4 * 3000, "{short} and {long} nodes read");
    }
}

/// The nodes that a style resolution reads after an append, less those it reads without `selector`
/// having to know the index of the new row.
fn reads_for_index(selector: &str, rows: usize) -> usize {
    let [with, without] = [selector, "li:first-child"].map(|selector| {
        let (mut doc, list) = list(&format!("{selector}{{color:red}}"), rows);
        append(&mut doc, list);
        doc.resolve_styles();
        append(&mut doc, list);
        let before = LINK_READS.get();
        doc.resolve_styles();
        LINK_READS.get() - before
    });
    with.saturating_sub(without)
}

#[test]
fn a_new_row_counts_on_from_the_last_one() {
    // The selector crate checks each cached index in a debug build, by counting from the start.
    if cfg!(debug_assertions) {
        return;
    }
    for selector in ["li:nth-child(even)", "li:nth-of-type(3n)"] {
        let reads = [1000, 4000].map(|rows| reads_for_index(selector, rows));
        assert!(
            reads.iter().all(|&reads| reads < 100),
            "{selector}: {reads:?}"
        );
    }
}

#[test]
fn the_last_index_is_forgotten_once_a_row_before_it_can_have_moved() {
    let (mut doc, list) = list("li:nth-child(even){color:red}", 4);
    let last = |doc: &Document| {
        let rare = doc.rare_doc.as_deref()?;
        rare.last_indexes.get(&list).copied()
    };
    let index = |node, child| {
        Some(LastIndex {
            node,
            child: Some(child),
            of_type: None,
        })
    };
    let rows = doc.children(list);
    assert_eq!(last(&doc), index(rows[3], 4));
    append(&mut doc, list);
    assert_eq!(last(&doc), index(rows[3], 4), "an append moves nothing");
    doc.resolve_styles();
    let added = doc.last_child(list).expect("the new row");
    assert_eq!(last(&doc), index(added, 5));
    doc.remove_node(rows[1]);
    assert_eq!(last(&doc), None);
    doc.resolve_styles();
    let row = create(&mut doc, "li");
    assert!(doc.insert_before(added, row));
    assert_eq!(last(&doc), None);
}

#[test]
fn removing_the_selected_option_looks_at_no_other_state() {
    for (css, attr) in [("", ""), ("option:checked{color:red}", " selected")] {
        let options = "<option>x</option>".repeat(1000);
        let mut doc = Document::from_html(&format!(
            "<!doctype html><style>{css}</style>\
             <select id=list><option{attr}>1</option><option disabled>2</option>{options}</select>"
        ));
        doc.resolve_styles();
        let select = doc.get_element_by_id("list").expect("the select");
        let options = doc.children(select);
        doc.remove_node(options[0]);
        let snapshots = doc.style_snapshots.as_ref().map_or(0, |map| map.len());
        assert!(snapshots <= 4, "{snapshots} elements changed");
        let checked = [1, 2, 3].map(|index: usize| {
            let option = doc.element(options[index]).expect("an option");
            option.state().contains(ElementState::CHECKED)
        });
        assert_eq!(checked, [false, true, false]);
    }
}

const SELECTORS: &[&str] = &[
    "li:nth-child(even)",
    "li:nth-last-child(2)",
    "li:first-child",
    "i:only-of-type",
    "li:nth-last-child(n + 3) ~ li",
    "ul:empty",
    ":not(:last-child)",
    "li:nth-child(2) b",
    "i:last-of-type",
    ".a + li",
    "li:nth-last-child(odd)",
    "li:only-child",
    "li:nth-of-type(2)",
    "li:last-of-type ~ i",
    "li:nth-last-child(-n + 3)",
    "li:last-child",
    ".a ~ i",
    "li:nth-child(2 of .a)",
    "li:nth-last-of-type(2) b",
    "li:first-child + *",
    "li:nth-last-child(2 of .a)",
    ":is(:nth-child(3), :nth-last-child(1))",
    "ul:has(> .a:nth-child(3))",
    "li:nth-last-child(n + 4)",
    "ul:has(> .a:last-child)",
    "li:nth-last-of-type(-n + 2) + *",
];

#[derive(Clone, Copy, Debug)]
enum Op {
    Insert(&'static str, bool),
    Mark(NodeId),
    Text,
    Move(NodeId),
    Detach(NodeId),
    Drop(NodeId),
}

#[derive(Clone, Copy, Debug)]
struct Step {
    op: Op,
    parent: NodeId,
    before: Option<NodeId>,
}

fn apply(doc: &mut Document, Step { op, parent, before }: Step) {
    let node = match op {
        Op::Insert(tag, is_marked) => {
            let node = create(doc, tag);
            if is_marked {
                let class = LocalName::from("class");
                assert!(doc.set_attr(node, class, NamespaceId::None, None, "a"));
            }
            node
        }
        Op::Text => doc.create_text("text"),
        Op::Mark(node) => {
            let class = LocalName::from("class");
            if !doc.remove_attr(node, &class, NamespaceId::None) {
                assert!(doc.set_attr(node, class, NamespaceId::None, None, "a"));
            }
            return;
        }
        Op::Move(node) => node,
        Op::Detach(node) => return doc.detach_node(node),
        Op::Drop(node) => return doc.remove_node(node),
    };
    // A node cannot move into itself or before itself. Both pages refuse that in the same way, so
    // the result does not matter.
    match before {
        Some(before) => doc.insert_before(before, node),
        None => doc.append_child(parent, node),
    };
}

/// The elements below `root`, also those in shadow trees.
fn elements(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let Some(element) = doc.element(node) {
            found.push(node);
            stack.extend(doc.children(node));
            let shadow = element.shadow_root();
            stack.extend(shadow.into_iter().flat_map(|root| doc.children(root)));
        }
    }
    found
}

/// The elements below `root` that can have a box. Others may keep a style that nobody updates.
fn shown_elements(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if doc.element(node).is_some() {
            found.push(node);
            stack.extend(flat_children(doc, node));
        }
    }
    found
}

fn random(state: &mut u32, below: usize) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state as usize % below
}

fn random_step(doc: &Document, top: NodeId, detached: &mut Vec<NodeId>, state: &mut u32) -> Step {
    let all = elements(doc, top);
    let shadow = |&node: &NodeId| doc.element(node)?.shadow_root();
    let mut parents = all.clone();
    parents.extend(all.iter().filter_map(shadow));
    let parent = parents[random(state, parents.len())];
    let children = doc.children(parent);
    let place = random(state, children.len() + 1);
    let before = children.get(place).copied();
    let taken = all[random(state, all.len())];
    // Whether what is around a slot can move into something that the slot takes depends on when the
    // slots were last filled, and that differs between the two pages.
    let has_slot = |&node: &NodeId| doc.is_html_tag(node, &local_name!("slot"));
    let op = match random(state, 16) {
        0 => Op::Text,
        1 | 2 if taken != top && !elements(doc, taken).iter().any(has_slot) => Op::Move(taken),
        12..=15 => Op::Mark(taken),
        3 if taken != top => {
            detached.push(taken);
            Op::Detach(taken)
        }
        4..=6 if taken != top => Op::Drop(taken),
        7 if !detached.is_empty() => Op::Move(detached.remove(0)),
        _ => {
            let tag = ["li", "li", "i", "b", "ul", "slot"][random(state, 6)];
            Op::Insert(tag, random(state, 2) == 0)
        }
    };
    Step { op, parent, before }
}

fn colors(doc: &Document, node: NodeId) -> (AbsoluteColor, AbsoluteColor) {
    let style = computed_style(doc, node).expect("a style");
    let background = &style.get_background().background_color;
    (
        *style.get_color(),
        background.resolve_to_absolute(style.get_color()),
    )
}

/// A page with two of the selectors, so that a parent also gets their flags together. With a host,
/// the rules of its tree have both as well, on the inside and for what the slots take.
fn page(first: &str, second: &str, has_host: bool) -> Document {
    let mut doc = Document::from_html(&format!(
        "<!doctype html><style>*{{color:#000;background-color:#fff}}\
         {first}{{color:#f00}}{second}{{background-color:#0f0}}</style>\
         <div id=top><ul><li class=a><b>1</b></li><li>2</li><i>3</i><li><b>4</b></li></ul>\
         <ul></ul><div id=host><li>5</li><i class=a>6</i></div></div>"
    ));
    if has_host {
        let host = doc.get_element_by_id("host").expect("the host");
        let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
        let shadow = shadow.expect("a shadow root");
        doc.add_shadow_stylesheet(
            shadow,
            &format!(
                "{first}{{color:#00f}}{second}{{background-color:#0ff}}\
                 ::slotted(.a){{color:#ff0}}::slotted(:nth-child(even)){{background-color:#ff0}}\
                 :host(.a) li,ul.a ::slotted(i){{color:#f0f}}:host(:empty) b{{color:#888}}"
            ),
        );
        let list = create(&mut doc, "ul");
        assert!(doc.append_child(shadow, list));
        for tag in ["li", "slot", "b", "li"] {
            let node = create(&mut doc, tag);
            assert!(doc.append_child(list, node));
        }
    }
    doc
}

/// The fresh page repeats all steps and then resolves its styles for the first time.
#[test]
fn random_changes_give_the_colors_of_a_fresh_page() {
    for index in 0..SELECTORS.len() * 2 {
        let first = SELECTORS[index % SELECTORS.len()];
        let second = SELECTORS[(index * 5 + 3) % SELECTORS.len()];
        let has_host = index >= SELECTORS.len();
        let mut state = 0x9e37_79b9 ^ (index as u32 + 1);
        let mut doc = page(first, second, has_host);
        doc.resolve_styles();
        let top = doc.get_element_by_id("top").expect("the top");
        let mut detached = Vec::new();
        let mut steps = Vec::new();
        for _ in 0..16 {
            for _ in 0..=random(&mut state, 4) {
                let step = random_step(&doc, top, &mut detached, &mut state);
                apply(&mut doc, step);
                steps.push(step);
            }
            doc.resolve_styles();
            let mut fresh = page(first, second, has_host);
            steps.iter().for_each(|&step| apply(&mut fresh, step));
            fresh.resolve_styles();
            let shown = shown_elements(&fresh, top);
            assert_eq!(shown_elements(&doc, top), shown, "after {steps:?}");
            for node in shown {
                assert_eq!(
                    colors(&doc, node),
                    colors(&fresh, node),
                    "{first} and {second}, host: {has_host}, on {node:?} after {steps:?}"
                );
            }
        }
    }
}

#[test]
fn rows_in_a_shadow_tree_and_in_a_slot_follow_their_position() {
    let build = || {
        let mut doc = Document::from_html(
            "<!doctype html><style>p{color:#000}</style>\
             <div id=host><p>1</p><p>2</p><p>3</p></div>",
        );
        let host = doc.get_element_by_id("host").expect("the host");
        let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
        let shadow = shadow.expect("a shadow root");
        doc.add_shadow_stylesheet(
            shadow,
            "::slotted(:nth-child(odd)){background-color:#0f0}\
             b:nth-last-child(2){color:#f00}b:nth-child(3n){background-color:#00f}",
        );
        let slot = create(&mut doc, "slot");
        assert!(doc.append_child(shadow, slot));
        for _ in 0..3 {
            let row = create(&mut doc, "b");
            assert!(doc.append_child(shadow, row));
        }
        (doc, host, shadow)
    };
    let change = |doc: &mut Document, host: NodeId, shadow: NodeId, step: usize| {
        let (parent, tag) = if step.is_multiple_of(2) {
            (host, "p")
        } else {
            (shadow, "b")
        };
        let rows = doc.children(parent);
        match step {
            0 | 1 => {
                let row = create(doc, tag);
                assert!(doc.append_child(parent, row));
            }
            2 | 3 => {
                let row = create(doc, tag);
                assert!(doc.insert_before(rows[1], row));
            }
            _ => doc.remove_node(rows[1]),
        }
    };
    let (mut doc, host, shadow) = build();
    doc.resolve_styles();
    for last in 0..6 {
        change(&mut doc, host, shadow, last);
        doc.resolve_styles();
        let (mut fresh, ..) = build();
        (0..=last).for_each(|step| change(&mut fresh, host, shadow, step));
        fresh.resolve_styles();
        let rows = [host, shadow].map(|parent| fresh.children(parent)).concat();
        for node in rows {
            assert_eq!(colors(&doc, node), colors(&fresh, node), "step {last}");
        }
    }
}

#[test]
fn auto_dir_scope_reads_sand_dir_state() {
    let mut doc = Document::from_html(
        "<!doctype html><body><div id=a dir=auto>x</div><div id=r dir=rtl>x</div>\
         <bdi id=b>x</bdi></body>",
    );
    doc.resolve_styles();
    let by_id = |id: &str| doc.get_element_by_id(id).expect(id);
    assert!(doc.is_auto_dir_scope(by_id("a")));
    assert!(doc.is_auto_dir_scope(by_id("b")));
    assert!(!doc.is_auto_dir_scope(by_id("r")));
}

#[test]
fn child_and_text_changes_feed_sand() {
    let (mut doc, list) = list("li{color:red}", 2);
    let row = create(&mut doc, "li");
    assert!(doc.append_child(list, row));
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, row).as_deref(), Some("rgb(255, 0, 0)"));

    let mut doc = Document::from_html(
        "<!doctype html><style>#d:empty{color:rgb(255, 0, 0)}</style><div id=d>x</div>",
    );
    doc.resolve_styles();
    let div = doc.get_element_by_id("d").expect("the div");
    assert_ne!(sand_color(&doc, div).as_deref(), Some("rgb(255, 0, 0)"));
    let text = doc.children(div)[0];
    assert!(doc.set_text(text, ""));
    doc.resolve_styles();
    assert_eq!(sand_color(&doc, div).as_deref(), Some("rgb(255, 0, 0)"));
}
