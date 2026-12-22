// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::LocalName;
use style::color::AbsoluteColor;

use crate::stylo_bridge::{computed_style, reset_restyle_count, restyle_count};
use crate::{Document, NamespaceId, NodeId, ShadowRootMode, LINK_READS};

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
        let first = doc.links(list).and_then(|links| links.first_child);
        assert!(doc.insert_before(first.expect("a row"), row));
    };
    let removals: Change = |doc, list, _| {
        let first = doc.links(list).and_then(|links| links.first_child);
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

fn elements(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if doc.element(node).is_some() {
            found.push(node);
            stack.extend(doc.children(node));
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
    let parent = all[random(state, all.len())];
    let children = doc.children(parent);
    let place = random(state, children.len() + 1);
    let before = children.get(place).copied();
    let taken = all[random(state, all.len())];
    let op = match random(state, 12) {
        0 => Op::Text,
        1 | 2 if taken != top => Op::Move(taken),
        3 if taken != top => {
            detached.push(taken);
            Op::Detach(taken)
        }
        4..=6 if taken != top => Op::Drop(taken),
        7 if !detached.is_empty() => Op::Move(detached.remove(0)),
        _ => {
            let tag = ["li", "li", "i", "b", "ul"][random(state, 5)];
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

/// Each page has two of the selectors, so that a parent also gets their flags together. The fresh
/// page repeats all steps and then resolves its styles for the first time.
#[test]
fn random_changes_give_the_colors_of_a_fresh_page() {
    for (index, first) in SELECTORS.iter().enumerate() {
        let second = SELECTORS[(index * 5 + 3) % SELECTORS.len()];
        let html = format!(
            "<!doctype html><style>*{{color:#000;background-color:#fff}}\
             {first}{{color:#f00}}{second}{{background-color:#0f0}}</style>\
             <div id=top><ul><li class=a><b>1</b></li><li>2</li><i>3</i><li><b>4</b></li></ul>\
             <ul></ul></div>"
        );
        let mut state = 0x9e37_79b9 ^ (index as u32 + 1);
        let mut doc = Document::from_html(&html);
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
            let mut fresh = Document::from_html(&html);
            steps.iter().for_each(|&step| apply(&mut fresh, step));
            fresh.resolve_styles();
            for node in elements(&fresh, top) {
                assert_eq!(
                    colors(&doc, node),
                    colors(&fresh, node),
                    "{first} and {second} on {node:?} after {steps:?}"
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
