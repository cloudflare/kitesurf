// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use std::rc::Rc;

#[derive(Default)]
struct FakeNode {
    node_type: u8,
    name: String,
    attrs: HashMap<String, String>,
    text: Option<String>,
    parent: Option<u32>,
    children: Vec<u32>,
    next_sibling: Option<u32>,
    previous_sibling: Option<u32>,
}

#[derive(Default)]
struct FakeDoc {
    nodes: HashMap<u32, FakeNode>,
    brands: HashMap<u32, i32>,
    deopt: u32,
    revalidations: Vec<u8>,
    reenter_brand: bool,
    reenter_revalidate: bool,
    reenter_wrap: bool,
    reentered: Rc<Cell<bool>>,
    peek_brand: Option<i32>,
    peek_mask: u32,
    wrap_arms: bool,
}

impl FastPathSource for FakeDoc {
    fn brand(&mut self, vm: &mut Vm, handle: HostHandle) -> i32 {
        if self.reenter_brand {
            self.reenter_brand = false;
            self.reentered.set(true);
            assert!(with_source(|_| ()).is_none());
            assert_eq!(brand_check(vm, HostHandle::new(77)), -1);
        }
        *self.brands.get(&handle.raw()).unwrap_or(&-1)
    }

    fn revalidate(&mut self, vm: &mut Vm, op: u8) -> u32 {
        if self.reenter_revalidate {
            self.reenter_revalidate = false;
            self.reentered.set(true);
            assert!(with_source(|_| ()).is_none());
            assert!(revalidate(vm, OP_TAG_NAME).is_none());
        }
        self.revalidations.push(op);
        self.deopt
    }

    fn node_type(&self, node: u32) -> Option<u8> {
        self.nodes.get(&node).map(|node| node.node_type)
    }

    fn node_name(&self, node: u32) -> Option<String> {
        self.nodes.get(&node).map(|node| node.name.clone())
    }

    fn attribute(&self, node: u32, name: &str) -> Option<Option<String>> {
        let node = self.nodes.get(&node)?;
        (node.node_type == 1).then(|| node.attrs.get(name).cloned())
    }

    fn text(&self, node: u32) -> Option<Option<String>> {
        self.nodes.get(&node).map(|node| node.text.clone())
    }

    fn parent(&self, node: u32) -> Option<Option<u32>> {
        Some(self.nodes.get(&node)?.parent)
    }

    fn first_child(&self, node: u32) -> Option<Option<u32>> {
        Some(self.nodes.get(&node)?.children.first().copied())
    }

    fn last_child(&self, node: u32) -> Option<Option<u32>> {
        Some(self.nodes.get(&node)?.children.last().copied())
    }

    fn next_sibling(&self, node: u32) -> Option<Option<u32>> {
        Some(self.nodes.get(&node)?.next_sibling)
    }

    fn previous_sibling(&self, node: u32) -> Option<Option<u32>> {
        Some(self.nodes.get(&node)?.previous_sibling)
    }

    fn wrap_node(&mut self, vm: &mut Vm, node: u32) -> Option<WrappedNode> {
        if self.reenter_wrap {
            self.reenter_wrap = false;
            self.reentered.set(true);
            assert!(with_source(|_| ()).is_none());
            assert_eq!(try_fast_get(vm, HostHandle::new(1), "tagName"), None);
        }
        if self.wrap_arms {
            arm_v8_ran();
        }
        Some(WrappedNode {
            value: vm.alloc_host_object(HostHandle::new(node), false),
            ran_js: self.wrap_arms,
            brand: self.peek_brand,
            shadow_mask: self.peek_mask,
        })
    }
}

fn element(name: &str) -> FakeNode {
    FakeNode {
        node_type: 1,
        name: name.to_owned(),
        ..FakeNode::default()
    }
}

fn text_node(text: &str) -> FakeNode {
    FakeNode {
        node_type: 3,
        name: "#text".to_owned(),
        text: Some(text.to_owned()),
        ..FakeNode::default()
    }
}

fn string_of(vm: &Vm, value: Value) -> String {
    let id = value.as_string().expect("expected string value");
    String::from_utf16(&vm.heap.string_code_units(id)).expect("valid utf16")
}

fn host_node(vm: &Vm, value: Value) -> u32 {
    let id = value.as_object().expect("expected host object");
    vm.heap.header(id).host_handle().raw()
}

fn get_str(vm: &mut Vm, handle: HostHandle, key: &str) -> String {
    let value = try_fast_get(vm, handle, key).unwrap();
    string_of(vm, value)
}

fn attr_str(vm: &mut Vm, handle: HostHandle, name: &str) -> String {
    let value = try_fast_get_attribute(vm, handle, name).unwrap();
    string_of(vm, value)
}

fn get_node(vm: &mut Vm, handle: HostHandle, key: &str) -> u32 {
    let value = try_fast_get(vm, handle, key).unwrap();
    host_node(vm, value)
}

fn fixture() -> FakeDoc {
    let mut div = element("DIV");
    div.attrs = HashMap::from([
        ("id".to_owned(), "box".to_owned()),
        ("class".to_owned(), "a b".to_owned()),
        ("title".to_owned(), "T".to_owned()),
        ("data-x".to_owned(), "1".to_owned()),
    ]);
    div.text = Some("hi €".to_owned());
    div.parent = Some(9);
    div.children = vec![11];
    div.next_sibling = Some(20);
    let mut body = element("BODY");
    body.children = vec![10];
    let mut small = element("SPAN");
    small.attrs.insert("id".to_owned(), "s".to_owned());
    small.parent = Some(9);
    small.previous_sibling = Some(10);
    let mut h2 = text_node("hello");
    h2.parent = Some(10);
    FakeDoc {
        nodes: HashMap::from([(10, div), (11, h2), (9, body), (20, small)]),
        brands: HashMap::from([(1, 10), (2, 11), (3, 20), (4, 9)]),
        ..FakeDoc::default()
    }
}

#[test]
fn bind_and_direct_property_text_attribute_reads() {
    fastpath_reset_stats();
    fastpath_bind(fixture());
    let mut vm = Vm::new();
    let h1 = HostHandle::new(1);
    let h2 = HostHandle::new(2);
    let h3 = HostHandle::new(3);
    let h4 = HostHandle::new(4);
    assert!(has_brands());
    assert_eq!(get_str(&mut vm, h1, "tagName"), "DIV");
    assert_eq!(get_str(&mut vm, h1, "nodeName"), "DIV");
    assert_eq!(
        try_fast_get(&mut vm, h1, "nodeType").unwrap(),
        Value::from_i32(1)
    );
    assert_eq!(get_str(&mut vm, h1, "id"), "box");
    assert_eq!(get_str(&mut vm, h1, "className"), "a b");
    assert_eq!(get_str(&mut vm, h1, "textContent"), "hi €");
    assert_eq!(get_str(&mut vm, h2, "textContent"), "hello");
    assert_eq!(attr_str(&mut vm, h1, "data-x"), "1");
    assert_eq!(
        try_fast_get_attribute(&mut vm, h1, "missing").unwrap(),
        Value::NULL
    );
    assert_eq!(try_fast_has_attribute(&mut vm, h1, "title"), Some(true));
    assert_eq!(try_fast_has_attribute(&mut vm, h1, "missing"), Some(false));
    assert_eq!(get_node(&mut vm, h1, "firstChild"), 11);
    assert_eq!(get_node(&mut vm, h1, "lastChild"), 11);
    assert_eq!(get_node(&mut vm, h2, "parentNode"), 10);
    assert_eq!(get_node(&mut vm, h2, "parentElement"), 10);
    assert_eq!(get_node(&mut vm, h3, "previousElementSibling"), 10);
    assert_eq!(get_node(&mut vm, h1, "nextElementSibling"), 20);
    assert_eq!(
        try_fast_get(&mut vm, h4, "parentNode").unwrap(),
        Value::NULL
    );
    assert_eq!(
        try_fast_get(&mut vm, h4, "parentElement").unwrap(),
        Value::NULL
    );
    assert_eq!(
        try_fast_get(&mut vm, h3, "firstChild").unwrap(),
        Value::NULL
    );
    assert_eq!(try_fast_get_attribute(&mut vm, h2, "id"), None);
}

#[test]
fn hit_and_miss_stats_track_brands_revalidations_and_fallbacks() {
    fastpath_reset_stats();
    fastpath_bind(fixture());
    let mut vm = Vm::new();
    let h1 = HostHandle::new(1);
    let miss = HostHandle::new(7);
    assert_eq!(brand_verdict(0, h1), None);
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    assert_eq!(brand_verdict(0, h1), Some(10));
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    assert_eq!(try_fast_get(&mut vm, h1, "notAKey"), None);
    assert_eq!(try_fast_get(&mut vm, miss, "tagName"), None);
    assert_eq!(try_fast_get(&mut vm, miss, "tagName"), None);
    assert_eq!(brand_verdict(0, miss), Some(-1));
    let stats = fastpath_stats();
    assert!(stats.contains("\"fastHits\":2"), "{stats}");
    assert!(stats.contains("\"brandChecks\":2"), "{stats}");
    assert!(stats.contains("\"revalidations\":1"), "{stats}");
    assert!(stats.contains("\"fallbacks\":3"), "{stats}");
    assert!(stats.contains("\"hitsByOp\":[0,0,2,"), "{stats}");
    assert!(is_fast_key("textContent"));
    assert!(!is_fast_key("notAKey"));
    evict_handle(0, h1.raw());
    assert_eq!(brand_verdict(0, h1), None);
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    let stats = fastpath_stats();
    assert!(stats.contains("\"fastHits\":3"), "{stats}");
    assert!(stats.contains("\"brandChecks\":3"), "{stats}");
    arm_v8_ran();
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    let stats = fastpath_stats();
    assert!(stats.contains("\"revalidations\":3"), "{stats}");
    count_peek();
    count_shadow_check();
    count_wrapper();
    count_v8_to_wind();
    let stats = fastpath_stats();
    assert!(stats.contains("\"peeks\":1"), "{stats}");
    assert!(stats.contains("\"shadowChecks\":1"), "{stats}");
    assert!(stats.contains("\"wrappers\":1"), "{stats}");
    assert!(stats.contains("\"v8ToWind\":1"), "{stats}");
}

#[test]
fn peek_brand_and_shadow_seed_only_when_the_epoch_holds() {
    fastpath_reset_stats();
    let mut doc = fixture();
    doc.peek_brand = Some(11);
    doc.peek_mask = 1 << OP_TAG_NAME;
    fastpath_bind(doc);
    let mut vm = Vm::new();
    let h1 = HostHandle::new(1);
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    let before = fastpath_epoch();
    let value = try_fast_get(&mut vm, h1, "firstChild").unwrap();
    let raw = host_node(&vm, value);
    assert_eq!(raw, 11);
    assert_eq!(fastpath_epoch(), before);
    assert_eq!(brand_verdict(0, HostHandle::new(raw)), Some(11));
    assert!(shadow_cleared(0, raw, OP_ID));
    assert!(!shadow_cleared(0, raw, OP_TAG_NAME));
    arm_v8_ran();
    assert!(!shadow_cleared(0, raw, OP_ID));
    assert_eq!(brand_verdict(0, HostHandle::new(raw)), Some(11));
    evict_node_verdict(11);
    assert_eq!(brand_verdict(0, HostHandle::new(raw)), None);
}

#[test]
fn wrapper_that_ran_js_arms_the_epoch_and_skips_shadow_seed() {
    fastpath_reset_stats();
    let mut doc = fixture();
    doc.peek_brand = Some(11);
    doc.wrap_arms = true;
    fastpath_bind(doc);
    let mut vm = Vm::new();
    let h1 = HostHandle::new(1);
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    let before = fastpath_epoch();
    let value = try_fast_get(&mut vm, h1, "firstChild").unwrap();
    let raw = host_node(&vm, value);
    assert!(fastpath_epoch() > before);
    assert_eq!(brand_verdict(0, HostHandle::new(raw)), Some(11));
    assert!(!shadow_cleared(0, raw, OP_ID));
}

#[test]
fn shadow_records_merge_per_slot_and_clear_on_eviction() {
    fastpath_reset_stats();
    fastpath_bind(fixture());
    record_shadow_cleared(0, 5, OP_ID);
    record_shadow_cleared(0, 5, OP_TAG_NAME);
    assert!(shadow_cleared(0, 5, OP_ID));
    assert!(shadow_cleared(0, 5, OP_TAG_NAME));
    evict_handle(0, 5);
    assert!(!shadow_cleared(0, 5, OP_ID));
    seed_shadow_cleared(0, 6, (1 << OP_ID) | (1 << OP_CLASS_NAME));
    assert!(shadow_cleared(0, 6, OP_CLASS_NAME));
    evict_node_verdict(999);
    assert!(shadow_cleared(0, 6, OP_CLASS_NAME));
}

#[test]
fn special_node_falls_back_while_neighbor_still_hits() {
    fastpath_reset_stats();
    fastpath_bind(fixture());
    let mut vm = Vm::new();
    let h1 = HostHandle::new(1);
    let h3 = HostHandle::new(3);
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    assert!(try_fast_get(&mut vm, h3, "tagName").is_some());
    fastpath_mark_special(10);
    assert_eq!(try_fast_get(&mut vm, h1, "tagName"), None);
    assert_eq!(try_fast_get_attribute(&mut vm, h1, "id"), None);
    assert_eq!(get_str(&mut vm, h3, "tagName"), "SPAN");
    let stats = fastpath_stats();
    assert!(stats.contains("\"fastHits\":3"), "{stats}");
    assert!(stats.contains("\"fallbacks\":2"), "{stats}");
    assert!(stats.contains("\"hitsByOp\":[0,0,3,"), "{stats}");
}

#[test]
fn deopt_mask_blocks_only_the_deopted_op() {
    fastpath_reset_stats();
    let mut doc = fixture();
    doc.deopt = 1 << OP_NODE_TYPE;
    fastpath_bind(doc);
    let mut vm = Vm::new();
    let h1 = HostHandle::new(1);
    assert_eq!(try_fast_get(&mut vm, h1, "nodeType"), None);
    assert_eq!(get_str(&mut vm, h1, "tagName"), "DIV");
    let stats = fastpath_stats();
    assert!(stats.contains("\"fastHits\":1"), "{stats}");
    assert!(stats.contains("\"fallbacks\":1"), "{stats}");
    let mask = 1u32 << OP_NODE_TYPE;
    assert!(stats.contains(&format!("\"deoptMask\":{mask}")), "{stats}");
}

#[test]
fn reentrant_source_callbacks_fall_back_without_panicking() {
    let mut vm = Vm::new();
    let h1 = HostHandle::new(1);

    let entered = Rc::new(Cell::new(false));
    let mut doc = fixture();
    doc.reenter_brand = true;
    doc.reentered = entered.clone();
    fastpath_reset_stats();
    fastpath_bind(doc);
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    assert!(entered.get());

    let entered = Rc::new(Cell::new(false));
    let mut doc = fixture();
    doc.reenter_revalidate = true;
    doc.reentered = entered.clone();
    fastpath_bind(doc);
    assert_eq!(get_str(&mut vm, h1, "tagName"), "DIV");
    assert!(entered.get());

    let entered = Rc::new(Cell::new(false));
    let mut doc = fixture();
    doc.reenter_wrap = true;
    doc.reentered = entered.clone();
    fastpath_bind(doc);
    assert_eq!(get_node(&mut vm, h1, "firstChild"), 11);
    assert!(entered.get());
}

#[test]
fn handle_verdicts_are_isolated_per_realm() {
    fastpath_reset_stats();
    fastpath_bind(fixture());
    let mut vm = Vm::new();
    let h1 = HostHandle::new(1);
    let previous = swap_realm_id(7);
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    assert_eq!(brand_verdict(7, h1), Some(10));
    assert_eq!(brand_verdict(9, h1), None);

    swap_realm_id(9);
    assert!(try_fast_get(&mut vm, h1, "tagName").is_some());
    evict_realm(7);
    assert_eq!(brand_verdict(7, h1), None);
    assert_eq!(brand_verdict(9, h1), Some(10));
    evict_handle(9, h1.raw());
    assert_eq!(brand_verdict(9, h1), None);
    swap_realm_id(previous);
}
