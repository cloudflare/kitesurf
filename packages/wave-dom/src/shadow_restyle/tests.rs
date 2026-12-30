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

fn add(doc: &mut Document, parent: NodeId, tag: &str) -> NodeId {
    let node = create(doc, tag);
    assert!(doc.append_child(parent, node));
    node
}

fn set(doc: &mut Document, node: NodeId, name: &str, value: &str) {
    assert!(doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value));
}

fn is_red(doc: &Document, node: NodeId) -> bool {
    let style = computed_style(doc, node).expect("a style");
    *style.get_color() == AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
}

/// A host with a child, and in its tree a box, a slot with a child of its own, and a part.
#[derive(Clone, Copy)]
struct Widget {
    host: NodeId,
    child: NodeId,
    shadow: NodeId,
    inner: NodeId,
    slot: NodeId,
    fallback: NodeId,
    part: NodeId,
}

fn add_widget(doc: &mut Document, parent: NodeId, rules: &str) -> Widget {
    let host = add(doc, parent, "div");
    let child = add(doc, host, "p");
    let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
    let shadow = shadow.expect("a shadow root");
    doc.add_shadow_stylesheet(shadow, rules);
    let inner = add(doc, shadow, "b");
    let slot = add(doc, inner, "slot");
    let fallback = add(doc, slot, "i");
    let part = add(doc, shadow, "u");
    set(doc, part, "part", "label");
    Widget {
        host,
        child,
        shadow,
        inner,
        slot,
        fallback,
        part,
    }
}

fn body(css: &str) -> (Document, NodeId) {
    let html = format!("<!doctype html><style>{css}</style><body><p>text</p>");
    let doc = Document::from_html(&html);
    let found = doc.query_selector(doc.root(), "body");
    let body = found.expect("a valid selector").expect("the body");
    (doc, body)
}

const RULES: &str = ":host(.on){color:red}:host(.on) i{color:blue}.on{color:red}.on ~ u{top:1px}\
    ::slotted(.on){color:red}b.on ::slotted(p){color:blue}b:hover{color:red}\
    u:nth-child(odd){left:1px}::slotted(:last-child){left:1px}";

type Change = fn(&mut Document, Widget);

const CHANGES: [(&str, Change); 10] = [
    ("a class of the host", |doc, widget| {
        set(doc, widget.host, "class", "on");
    }),
    ("a class of its child", |doc, widget| {
        set(doc, widget.child, "class", "on");
    }),
    ("a class in its tree", |doc, widget| {
        set(doc, widget.inner, "class", "on");
    }),
    ("a hover", |doc, widget| {
        assert!(doc.set_hover_node(Some(widget.inner)));
    }),
    ("a new child", |doc, widget| {
        add(doc, widget.host, "p");
    }),
    ("a new element in its tree", |doc, widget| {
        add(doc, widget.shadow, "u");
    }),
    ("its child goes", |doc, widget| {
        doc.remove_node(widget.child);
    }),
    ("its slot goes", |doc, widget| {
        doc.remove_node(widget.slot);
    }),
    ("its child has no slot", |doc, widget| {
        set(doc, widget.child, "slot", "other");
    }),
    ("another sheet", |doc, widget| {
        doc.add_shadow_stylesheet(widget.shadow, "b{color:red}");
    }),
];

#[test]
fn a_change_in_one_host_costs_the_same_among_many() {
    for (name, change) in CHANGES {
        let styled = [10, 40].map(|hosts| {
            let (mut doc, body) = body("p.on{color:red}.on + div{color:red}div:hover{color:red}");
            let widgets: Vec<Widget> = (0..hosts)
                .map(|_| add_widget(&mut doc, body, RULES))
                .collect();
            doc.resolve_styles();
            change(&mut doc, widgets[5]);
            assert!(!doc.full_restyle_needed, "{name}");
            reset_restyle_count();
            doc.resolve_styles();
            restyle_count()
        });
        assert_eq!(styled[0], styled[1], "{name}");
        assert!(styled[0] <= 12, "{name} styles {} elements", styled[0]);
    }
}

#[test]
fn a_host_that_comes_or_goes_leaves_the_others_alone() {
    let (mut doc, body) = body("");
    for _ in 0..20 {
        add_widget(&mut doc, body, RULES);
    }
    doc.resolve_styles();
    let widget = add_widget(&mut doc, body, RULES);
    let styled = [false, true].map(|goes| {
        if goes {
            doc.remove_node(widget.host);
        }
        reset_restyle_count();
        doc.resolve_styles();
        restyle_count()
    });
    assert!(styled[0] <= 10, "{} elements", styled[0]);
    assert!(styled[1] <= 3, "{} elements", styled[1]);
}

/// Each rule leads from the element that gets the class to the one that has to become red.
#[test]
fn a_class_reaches_what_the_rules_of_each_tree_lead_to() {
    type Pick = fn(Widget) -> NodeId;
    let cases: [(&str, &str, Pick, Pick); 9] = [
        ("", ":host(.on) b", |w| w.host, |w| w.inner),
        ("", ":host(.on) ::slotted(p)", |w| w.host, |w| w.child),
        ("", "b.on ::slotted(*)", |w| w.inner, |w| w.child),
        ("", ".on ~ u", |w| w.inner, |w| w.part),
        ("", "::slotted(.on)", |w| w.child, |w| w.child),
        ("", "slot.on", |w| w.slot, |w| w.child),
        (".on::part(label)", "", |w| w.host, |w| w.part),
        ("div:has(.on)::part(label)", "", |w| w.child, |w| w.part),
        ("", ":host(:has(.on)) b", |w| w.child, |w| w.inner),
    ];
    for (outside, inside, from, to) in cases {
        let rule = |selector: &str| match selector {
            "" => String::new(),
            _ => format!("{selector}{{color:red}}"),
        };
        let (mut doc, body) = body(&rule(outside));
        let widget = add_widget(&mut doc, body, &rule(inside));
        doc.resolve_styles();
        let case = format!("{outside}{inside}");
        assert!(!is_red(&doc, to(widget)), "{case}");
        set(&mut doc, from(widget), "class", "on");
        doc.resolve_styles();
        assert!(is_red(&doc, to(widget)), "{case}");
        set(&mut doc, from(widget), "class", "");
        doc.resolve_styles();
        assert!(!is_red(&doc, to(widget)), "{case}");
    }
}

/// A new value takes a path of its own through the marks, as the boxes of the field all stay.
#[test]
fn the_state_of_a_field_reaches_what_the_rules_lead_to() {
    for (outside, inside) in [
        ("", "::slotted(:placeholder-shown)"),
        ("p:has(+ :placeholder-shown)", ""),
        (":placeholder-shown", ""),
    ] {
        let rule = |selector: &str| match selector {
            "" => String::new(),
            _ => format!("{selector}{{color:red}}"),
        };
        let (mut doc, body) = body(&rule(outside));
        let widget = add_widget(&mut doc, body, &rule(inside));
        let field = add(&mut doc, widget.host, "input");
        set(&mut doc, field, "placeholder", "hint");
        doc.resolve_styles();
        let case = format!("{outside}{inside}");
        let red = |doc: &Document| [widget.child, field].map(|node| is_red(doc, node));
        let before = red(&doc);
        assert!(before.contains(&true), "{case}");
        set(&mut doc, field, "value", "text");
        doc.resolve_styles();
        assert_eq!(red(&doc), [false; 2], "{case}");
        set(&mut doc, field, "value", "");
        doc.resolve_styles();
        assert_eq!(red(&doc), before, "{case}");
    }
}

/// The traversal gets to the first slot before it sees the change, which is in the second one.
#[test]
fn a_class_reaches_a_sibling_in_an_earlier_slot() {
    let (mut doc, body) = body(".on ~ p{color:red}");
    let widget = add_widget(&mut doc, body, "");
    let late = add(&mut doc, widget.shadow, "slot");
    set(&mut doc, late, "name", "late");
    set(&mut doc, widget.child, "slot", "late");
    let sibling = add(&mut doc, widget.host, "p");
    doc.resolve_styles();
    set(&mut doc, widget.child, "class", "on");
    doc.resolve_styles();
    assert!(is_red(&doc, sibling));
}

#[test]
fn what_a_slot_shows_has_its_style() {
    let rules = "slot{color:red}:host(:empty) u{color:red}";
    let (mut doc, body) = body("");
    let Widget {
        host,
        child,
        slot,
        fallback,
        part,
        ..
    } = add_widget(&mut doc, body, rules);
    doc.resolve_styles();
    assert!(is_red(&doc, child));
    assert!(!is_red(&doc, part));
    doc.detach_node(child);
    doc.resolve_styles();
    assert!(is_red(&doc, fallback));
    assert!(is_red(&doc, part), "the host is empty");
    set(&mut doc, slot, "name", "other");
    assert!(doc.append_child(host, child));
    doc.resolve_styles();
    assert_eq!(doc.assigned_slot(child), None);
    assert!(!is_red(&doc, part));
    set(&mut doc, child, "slot", "other");
    doc.resolve_styles();
    assert_eq!(doc.assigned_slot(child), Some(slot));
    assert!(is_red(&doc, child));
}

#[test]
fn a_host_that_moves_with_a_box_around_it_keeps_its_slots() {
    let (mut doc, body) = body("");
    let around = add(&mut doc, body, "div");
    let widget = add_widget(&mut doc, around, "slot{color:red}");
    let other = add_widget(&mut doc, body, "slot{color:red}");
    doc.resolve_styles();
    let target = add(&mut doc, body, "div");
    assert!(doc.append_child(target, around));
    doc.remove_node(other.host);
    assert_eq!(doc.assigned_slot(widget.child), Some(widget.slot));
    doc.resolve_styles();
    assert_eq!(doc.assigned_slot(widget.child), Some(widget.slot));
    assert!(is_red(&doc, widget.child));
}

/// A slot takes a child from outside of its tree, so a walk can reach that child by two ways. With
/// hosts in each other it must not take both of them at every level.
#[test]
fn hosts_in_each_other_do_not_double_the_walk() {
    let [few, many] = [6, 12].map(|depth| {
        let (mut doc, body) = body("");
        let first = add_widget(&mut doc, body, "");
        let mut last = first;
        for _ in 1..depth {
            last = add_widget(&mut doc, last.child, "");
        }
        doc.resolve_styles();
        let before = LINK_READS.get();
        set(&mut doc, first.host, "lang", "pt");
        doc.resolve_styles();
        LINK_READS.get() - before
    });
    assert!(many < few * 8, "{few} and {many} nodes read");
}
