// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::LocalName;

use super::{ChildChange, ChildPlace, MAX_CHANGES};
use crate::element::NamespaceId;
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
        ChildPlace::New(new),
        ChildPlace::After(page.items[2]),
        ChildPlace::Before(new),
        ChildPlace::New(last),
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
        ChildPlace::New(page.items[0]),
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

    let mut page = List::new(1);
    for count in 1..=MAX_CHANGES + 1 {
        let new = page.create();
        assert!(page.doc.append_child(page.list, new));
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
    assert_eq!(page.places(), Some(vec![ChildPlace::New(new)]));
}
