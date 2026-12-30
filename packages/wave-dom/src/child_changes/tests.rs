// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::LocalName;

use super::{ChildChange, ChildPlace, MAX_CHANGES, is_hidden, makes_box_itself};
use crate::element::NamespaceId;
use crate::sand_damage::display_is_none;
use crate::sand_dom::styled_by_both;
use crate::{Damage, Document, NodeId};

struct List {
    doc: Document,
    list: NodeId,
    items: Vec<NodeId>,
}

impl List {
    fn new(count: usize) -> Self {
        let html = format!("<main>{}</main>", "<p>item</p>".repeat(count));
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        doc.take_damage();
        let main = doc.query_selector(doc.root(), "main");
        let list = main.expect("selector").expect("element");
        let items = doc.children(list);
        Self { doc, list, items }
    }

    fn create(&mut self) -> NodeId {
        let name = LocalName::from("p");
        let item = self.doc.create_element(name, NamespaceId::Html, None);
        self.set_attr(item, "class", "new");
        assert!(self.doc.set_inner_html(item, "<b>new</b> item"));
        item
    }

    fn set_attr(&mut self, node: NodeId, name: &str, value: &str) {
        let name = LocalName::from(name);
        self.doc
            .set_attr(node, name, NamespaceId::None, None, value);
    }

    fn places(&self) -> Option<Vec<ChildPlace>> {
        let changes = self.doc.child_changes()?.iter();
        let place = |&ChildChange { parent, place }: &ChildChange| {
            assert_eq!(parent, self.list);
            place
        };
        Some(changes.map(place).collect())
    }
}

#[test]
fn a_changed_list_names_the_new_children_and_the_gaps() {
    let mut page = List::new(4);
    let (new, last) = (page.create(), page.create());
    assert_eq!(page.places(), None, "nothing on the page changed yet");
    assert!(page.doc.insert_before(page.items[1], new));
    page.doc.remove_node(page.items[3]);
    page.doc.detach_node(page.items[0]);
    assert!(page.doc.append_child(page.list, last));
    let expected = [
        ChildPlace::New {
            first: new,
            last: new,
        },
        ChildPlace::After(page.items[2]),
        ChildPlace::Before(new),
        ChildPlace::New { first: last, last },
    ];
    for step in ["before", "after"] {
        assert_eq!(page.places(), Some(expected.to_vec()), "{step} a restyle");
        let boxes = Damage::CONSTRUCT_BOX | Damage::COUNTERS | Damage::SLOTS;
        assert!(page.doc.damage().contains(boxes), "{step} a restyle");
        page.doc.resolve_styles();
    }
    assert!(page.doc.is_layout_dirty(new));
    page.doc.take_damage();
    assert_eq!(page.places(), None);
}

#[test]
fn a_moved_child_leaves_a_gap_and_is_new_where_it_goes() {
    let mut page = List::new(3);
    assert!(page.doc.append_child(page.list, page.items[0]));
    let expected = [
        ChildPlace::Before(page.items[1]),
        ChildPlace::New {
            first: page.items[0],
            last: page.items[0],
        },
    ];
    assert_eq!(page.places(), Some(expected.to_vec()));
}

#[test]
fn a_change_that_needs_other_boxes_too_hides_the_places() {
    let display = |page: &mut List| {
        page.set_attr(page.items[0], "style", "display:flex");
        page.doc.resolve_styles();
    };
    let counter = |page: &mut List| {
        page.set_attr(page.items[0], "style", "counter-increment:n");
        page.doc.resolve_styles();
    };
    let empty = |page: &mut List| {
        let text = page.doc.children(page.items[0])[0];
        page.doc.remove_node(text);
    };
    let html = |page: &mut List| {
        assert!(page.doc.set_inner_html(page.items[0], "<i>other</i>"));
    };
    type Change<'a> = &'a dyn Fn(&mut List);
    let changes: [(&str, Change<'_>); 4] = [
        ("display", &display),
        ("counter", &counter),
        ("empty", &empty),
        ("html", &html),
    ];
    for (name, change) in changes {
        let mut page = List::new(2);
        let new = page.create();
        assert!(page.doc.append_child(page.list, new));
        assert!(page.places().is_some(), "{name}");
        change(&mut page);
        assert_eq!(page.places(), None, "{name}");
        assert!(page.doc.damage().contains(Damage::CONSTRUCT_BOX), "{name}");
    }
}

#[test]
fn a_list_without_children_or_with_too_many_changes_has_no_places() {
    let mut page = List::new(1);
    page.doc.remove_node(page.items[0]);
    assert_eq!(page.places(), None);
    assert!(page.doc.damage().contains(Damage::CONSTRUCT_BOX));

    let mut page = List::new(MAX_CHANGES + 2);
    for count in 1..=MAX_CHANGES + 1 {
        let new = page.create();
        assert!(page.doc.insert_before(page.items[count - 1], new));
        assert_eq!(page.places().is_some(), count <= MAX_CHANGES, "{count}");
    }
}

#[test]
fn changes_come_back_after_other_damage_was_looked_at() {
    let mut page = List::new(1);
    let new = page.create();
    assert!(page.doc.append_child(page.list, new));
    let held = page.doc.hold_child_changes();
    assert_eq!(page.places(), None);
    let damage = page.doc.take_damage();
    assert!(!damage.contains(Damage::CONSTRUCT_BOX));
    page.doc.put_back_child_changes(held);
    assert_eq!(
        page.places(),
        Some(vec![ChildPlace::New {
            first: new,
            last: new,
        }])
    );
}

#[test]
fn consecutive_appends_and_forward_inserts_form_one_run() {
    let mut page = List::new(2);
    let new: Vec<NodeId> = (0..1_000).map(|_| page.create()).collect();
    for &node in &new {
        assert!(page.doc.append_child(page.list, node));
    }
    assert_eq!(
        page.places(),
        Some(vec![ChildPlace::New {
            first: new[0],
            last: new[999],
        }])
    );

    let mut page = List::new(2);
    let new: Vec<NodeId> = (0..100).map(|_| page.create()).collect();
    for &node in &new {
        assert!(page.doc.insert_before(page.items[1], node));
    }
    assert_eq!(
        page.places(),
        Some(vec![ChildPlace::New {
            first: new[0],
            last: new[99],
        }])
    );
}

#[test]
fn removed_neighbors_collapse_into_one_gap() {
    let mut page = List::new(101);
    for &item in page.items[1..].iter().rev() {
        page.doc.remove_node(item);
    }
    assert_eq!(page.places(), Some(vec![ChildPlace::After(page.items[0])]));

    let mut page = List::new(101);
    for &item in &page.items[..100] {
        page.doc.remove_node(item);
    }
    assert_eq!(
        page.places(),
        Some(vec![ChildPlace::Before(page.items[100])])
    );

    for backward in [false, true] {
        let mut page = List::new(102);
        let removed: Vec<NodeId> = page.items[1..101].to_vec();
        if backward {
            for &item in removed.iter().rev() {
                page.doc.remove_node(item);
            }
        } else {
            for &item in &removed {
                page.doc.remove_node(item);
            }
        }
        assert_eq!(page.places(), Some(vec![ChildPlace::After(page.items[0])]));
    }

    let mut page = List::new(102);
    for &item in &page.items[1..101] {
        page.doc.remove_node(item);
    }
    assert_eq!(page.places(), Some(vec![ChildPlace::After(page.items[0])]));
    page.doc.remove_node(page.items[0]);
    assert_eq!(
        page.places(),
        Some(vec![ChildPlace::Before(page.items[101])])
    );
}

#[test]
fn mutating_a_run_keeps_its_endpoints_valid() {
    let mut page = List::new(1);
    let (a, b, c, d) = (page.create(), page.create(), page.create(), page.create());
    for node in [a, b, c, d] {
        assert!(page.doc.append_child(page.list, node));
    }
    assert_eq!(
        page.places(),
        Some(vec![ChildPlace::New { first: a, last: d }])
    );

    page.doc.remove_node(b);
    assert_eq!(
        page.places(),
        Some(vec![
            ChildPlace::New { first: a, last: d },
            ChildPlace::After(a),
        ])
    );

    let x = page.create();
    assert!(page.doc.insert_before(c, x));
    let children = page.doc.children(page.list);
    let position = |node: NodeId| children.iter().position(|&child| child == node);
    assert!(position(a) < position(x) && position(x) < position(d));
    assert_eq!(
        page.places(),
        Some(vec![
            ChildPlace::New { first: a, last: d },
            ChildPlace::After(a),
            ChildPlace::New { first: x, last: x },
        ])
    );

    page.doc.remove_node(a);
    assert_eq!(
        page.places(),
        Some(vec![
            ChildPlace::New { first: x, last: d },
            ChildPlace::After(page.items[0]),
            ChildPlace::New { first: x, last: x },
        ])
    );

    assert!(page.doc.insert_before(x, d));
    let places = page.places().expect("places");
    assert!(places.contains(&ChildPlace::New { first: x, last: c }));
    assert!(places.contains(&ChildPlace::New { first: d, last: d }));
    let children = page.doc.children(page.list);
    for place in places {
        if let ChildPlace::New { first, last } = place {
            let position = |node: NodeId| children.iter().position(|&child| child == node);
            assert!(position(first) <= position(last), "{place:?}");
        }
    }

    page.doc.remove_node(c);
    page.doc.remove_node(x);
    page.doc.remove_node(d);
    assert_eq!(page.places(), Some(vec![ChildPlace::After(page.items[0])]));
}

#[test]
fn makes_boxes_scans_across_a_run() {
    let mut page = List::new(2);
    for _ in 0..10 {
        let comment = page.doc.create_comment("note");
        assert!(page.doc.append_child(page.list, comment));
    }
    assert!(!page.doc.child_changes_make_boxes());

    let new = page.create();
    assert!(page.doc.append_child(page.list, new));
    assert_eq!(page.places().unwrap().len(), 1);
    assert!(page.doc.child_changes_make_boxes());
}

#[test]
fn detach_all_children_clears_recorded_runs_and_gaps() {
    let mut page = List::new(2);
    let (a, b) = (page.create(), page.create());
    assert!(page.doc.append_child(page.list, a));
    assert!(page.doc.append_child(page.list, b));
    assert_eq!(
        page.places(),
        Some(vec![ChildPlace::New { first: a, last: b }])
    );
    assert_eq!(page.doc.detach_all_children(page.list).len(), 4);
    assert_eq!(page.places(), None);
    assert!(page.doc.damage().contains(Damage::CONSTRUCT_BOX));

    let mut page = List::new(2);
    let body = page
        .doc
        .query_selector(page.doc.root(), "body")
        .unwrap()
        .unwrap();
    let keep = page.create();
    assert!(page.doc.append_child(body, keep));
    page.doc.resolve_styles();
    page.doc.take_damage();
    let (a, b) = (page.create(), page.create());
    assert!(page.doc.append_child(page.list, a));
    assert!(page.doc.append_child(page.list, b));
    page.doc.detach_node(page.list);
    assert_eq!(page.doc.detach_all_children(page.list).len(), 4);
    assert!(page.doc.append_child(body, page.list));
    let changes = page.doc.child_changes().expect("changes");
    assert!(changes.iter().all(|change| change.parent != page.list));
}

#[test]
fn hidden_and_contents_boxes_read_sand_styles() {
    let html = "<!doctype html><style>.h{display:none}.c{display:contents}</style>\
                <body><div id=h class=h><p id=inside>x</p></div>\
                <div id=c class=c><p id=child>x</p></div><div id=ok>x</div></body>";
    let (doc, styles) = styled_by_both(html);
    let by_id = |id: &str| doc.get_element_by_id(id).expect(id);
    for id in ["h", "inside", "c", "child", "ok"] {
        let node = by_id(id);
        let sand = styles.style_for(node.index() as usize);
        match doc.computed_style(node) {
            Some(stylo) => {
                let display = stylo.get_box().display;
                assert_eq!(
                    display_is_none(&styles.pool, sand),
                    display.is_none(),
                    "{id} display none"
                );
                let is_contents =
                    styles.pool.get(sand).display == sand::computed::DisplayMode::Contents;
                assert_eq!(is_contents, display.is_contents(), "{id} display contents");
            }
            None => assert!(
                is_hidden(&doc, node),
                "{id} has no Stylo style and must be hidden"
            ),
        }
    }
    assert!(is_hidden(&doc, by_id("inside")));
    assert!(!is_hidden(&doc, by_id("child")));
    assert!(!makes_box_itself(&doc, by_id("h")));
    assert!(makes_box_itself(&doc, by_id("child")));
    assert!(!doc.can_rebuild_text_parent(by_id("c")));
    assert!(doc.can_rebuild_text_parent(by_id("child")));
}
