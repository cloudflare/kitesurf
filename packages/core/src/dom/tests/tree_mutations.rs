// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;

fn id(dom: &DomHandle, selector: &str) -> u32 {
    let found = dom.query_selector(selector).ok().unwrap_or(-1);
    u32::try_from(found).unwrap_or_else(|_| panic!("{selector} not found"))
}

#[test]
fn insert_child_node_appends_moves_and_reports_flags() {
    const HAS_NAMES: u32 = 1;
    const HAS_RESOURCES: u32 = 2;
    const WAS_MOVED: u32 = 4;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("ul");
    assert!(dom.append_child_node(body, parent));

    let plain = dom.create_element("li");
    assert_eq!(dom.insert_child_node(parent, plain, -1, true, false), 0.0);
    let named = dom.create_element("li");
    assert!(dom.set_attribute(named, "id", "a"));
    assert_eq!(
        dom.insert_child_node(parent, named, -1, true, false),
        f64::from(HAS_NAMES)
    );
    let script = dom.create_element("script");
    assert_eq!(
        dom.insert_child_node(parent, script, -1, true, false),
        f64::from(HAS_RESOURCES)
    );
    assert_eq!(dom.child_ids(parent), vec![plain, named, script]);

    let expected_move = (((u64::from(parent) + 1) << 4) | u64::from(WAS_MOVED)) as f64;
    let intra = dom.insert_child_node(parent, plain, -1, false, false);
    assert_eq!(intra, expected_move);
    assert_eq!(dom.child_ids(parent), vec![named, script, plain]);

    let other = dom.create_element("ol");
    assert!(dom.append_child_node(body, other));
    let cross = dom.insert_child_node(other, named, -1, false, false);
    assert_eq!(cross, expected_move);
    assert_eq!(dom.child_ids(parent), vec![script, plain]);
    assert_eq!(dom.child_ids(other), vec![named]);
    assert_eq!(dom.child_ids(body), vec![parent, other]);
}

#[test]
fn insert_child_node_fallback_and_self_ref() {
    const WAS_MOVED: u32 = 4;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("div");
    assert!(dom.append_child_node(body, parent));
    let child = dom.create_element("span");
    assert!(dom.append_child_node(parent, child));

    assert_eq!(dom.insert_child_node(child, parent, -1, false, false), -1.0);
    assert!(dom.child_ids(child).is_empty());
    assert_eq!(dom.child_ids(parent), vec![child]);

    assert_eq!(
        dom.insert_child_node(parent, parent, -1, false, false),
        -1.0
    );
    assert_eq!(dom.child_ids(parent), vec![child]);

    let other = dom.create_element("em");
    assert_eq!(dom.insert_child_node(parent, other, 0, false, false), -1.0);
    assert_eq!(dom.child_ids(parent), vec![child]);
    let stranger = dom.create_element("b");
    assert_eq!(
        dom.insert_child_node(parent, other, stranger as i32, false, false),
        -1.0
    );
    assert_eq!(dom.child_ids(parent), vec![child]);

    let before = dom.create_element("i");
    let after = dom.create_element("u");
    assert!(dom.append_child_node(parent, before));
    assert!(dom.append_child_node(parent, after));
    let result = dom.insert_child_node(parent, child, child as i32, false, false);
    assert_eq!(result as u64 & u64::from(WAS_MOVED), u64::from(WAS_MOVED));
    assert_eq!(dom.child_ids(parent), vec![child, before, after]);
}

#[test]
fn insert_child_node_detached_parent_flag() {
    const WAS_MOVED: u32 = 4;
    const IN_DETACHED_PARENT: u32 = 8;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");

    let detached = dom.create_element("div");
    let child = dom.create_element("span");
    assert_eq!(
        dom.insert_child_node(detached, child, -1, false, false),
        0.0
    );
    let target = dom.create_element("p");
    let result = dom.insert_child_node(target, child, -1, false, true);
    let bits = result as u64;
    assert_eq!(
        bits & u64::from(IN_DETACHED_PARENT),
        u64::from(IN_DETACHED_PARENT)
    );
    assert_eq!(bits & u64::from(WAS_MOVED), u64::from(WAS_MOVED));

    let connected = dom.create_element("div");
    assert!(dom.append_child_node(body, connected));
    let child = dom.create_element("span");
    assert_eq!(
        dom.insert_child_node(connected, child, -1, false, false),
        0.0
    );
    let target = dom.create_element("p");
    let result = dom.insert_child_node(target, child, -1, false, true);
    let bits = result as u64;
    assert_eq!(bits & u64::from(IN_DETACHED_PARENT), 0);
    assert_eq!(bits & u64::from(WAS_MOVED), u64::from(WAS_MOVED));
}

#[test]
fn remove_child_node_validates_parent_resources_and_flags() {
    const HAS_NAMES: u32 = 1;
    const IN_DETACHED_PARENT: u32 = 8;
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("div");
    assert!(dom.append_child_node(body, parent));

    let stranger = dom.create_element("span");
    assert_eq!(dom.remove_child_node(parent, stranger, true, false), -1);

    let named = dom.create_element("div");
    assert!(dom.set_attribute(named, "id", "a"));
    assert!(dom.append_child_node(parent, named));
    assert_eq!(
        dom.remove_child_node(parent, named, true, false),
        HAS_NAMES as i32
    );
    assert!(dom.child_ids(parent).is_empty());

    let iframe = dom.create_element("iframe");
    assert!(dom.set_attribute(iframe, "id", "f"));
    assert!(dom.append_child_node(parent, iframe));
    assert_eq!(dom.remove_child_node(parent, iframe, true, false), -1);
    assert_eq!(dom.child_ids(parent), vec![iframe]);

    let detached = dom.create_element("div");
    let child = dom.create_element("span");
    assert!(dom.append_child_node(detached, child));
    let result = dom.remove_child_node(detached, child, false, true);
    assert_eq!(
        result & IN_DETACHED_PARENT as i32,
        IN_DETACHED_PARENT as i32
    );
    assert!(dom.child_ids(detached).is_empty());
}

#[test]
fn insert_and_remove_reject_retired_handles() {
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let body = id(&dom, "body");
    let parent = dom.create_element("div");
    assert!(dom.append_child_node(body, parent));

    let retired = dom.create_element("span");
    let retired_id = dom
        .resolve_node_id(retired)
        .expect("retired handle resolves");
    assert!(dom.drop_node(retired));
    let live = dom.create_element("em");
    let live_id = dom.resolve_node_id(live).expect("live handle resolves");
    assert_eq!(retired_id.index(), live_id.index());
    assert_ne!(retired_id, live_id);

    assert_eq!(
        dom.insert_child_node(parent, retired, -1, false, false),
        -1.0
    );
    assert!(dom.child_ids(parent).is_empty());
    assert_eq!(
        dom.insert_child_node(parent, live, retired as i32, false, false),
        -1.0
    );
    assert!(dom.child_ids(parent).is_empty());
    assert!(dom.insert_child_node(parent, live, -1, false, false) >= 0.0);
    assert_eq!(dom.child_ids(parent), vec![live]);
    assert_eq!(dom.remove_child_node(parent, retired, false, false), -1);
    assert_eq!(dom.child_ids(parent), vec![live]);
    assert!(dom.remove_child_node(parent, live, false, false) >= 0);
    assert!(dom.child_ids(parent).is_empty());
}
