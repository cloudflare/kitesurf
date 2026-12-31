// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM fast-path source binding Blitz node data to the V8 shim callbacks.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use blitz_dom::{NodeData, ns};
use blitz_html::HtmlDocument;
use blitz_traits::NodeId;
use js_sys::Function;
use wasm_bindgen::{JsCast, JsValue};
use wind::host::HostHandle;
use wind::vm::Vm;

use super::convert::v8_to_wind;
use super::handles::{SharedRef, VmSwap};
use crate::js::wind_dom_fastpath::WrappedNode;
use crate::NodeHandleMap;

thread_local! {
    static CURRENT_SHARED: RefCell<Option<SharedRef>> = const { RefCell::new(None) };
}

/// Returns the stable identity of a realm's shared state.
pub(super) fn realm_id(shared: &SharedRef) -> usize {
    Rc::as_ptr(shared) as usize
}

struct SharedGuard {
    previous: Option<SharedRef>,
    previous_realm: usize,
}

impl Drop for SharedGuard {
    fn drop(&mut self) {
        CURRENT_SHARED.with(|cell| *cell.borrow_mut() = self.previous.take());
        crate::js::wind_dom_fastpath::swap_realm_id(self.previous_realm);
    }
}

pub(crate) fn with_shared<R>(shared: SharedRef, run: impl FnOnce() -> R) -> R {
    let previous_realm = crate::js::wind_dom_fastpath::swap_realm_id(realm_id(&shared));
    let previous = CURRENT_SHARED.with(|cell| cell.replace(Some(shared)));
    let _guard = SharedGuard {
        previous,
        previous_realm,
    };
    run()
}

fn current_shared() -> Option<SharedRef> {
    CURRENT_SHARED.with(|cell| cell.borrow().clone())
}

#[allow(clippy::too_many_arguments)] // one per hook of the DOM shim's binding
pub(crate) fn bind(
    doc: Weak<RefCell<HtmlDocument>>,
    node_handles: Weak<RefCell<NodeHandleMap>>,
    brand: Function,
    revalidate: Function,
    wrapper: Function,
    peek: Option<Function>,
    element_proto: JsValue,
    document: JsValue,
) {
    super::glue::set_fastpath_roots(&element_proto, &document);
    let source = DomSource {
        doc,
        node_handles,
        brand,
        revalidate,
        wrapper,
        peek,
    };
    crate::js::wind_dom_fastpath::fastpath_bind(source);
}

pub(crate) fn mark_special(node_id: u32) {
    crate::js::wind_dom_fastpath::fastpath_mark_special(node_id);
}

pub(crate) fn evict_node_verdict(node_id: u32) {
    crate::js::wind_dom_fastpath::evict_node_verdict(node_id);
}

pub(crate) fn stats_json() -> String {
    crate::js::wind_dom_fastpath::fastpath_stats()
}

struct DomSource {
    doc: Weak<RefCell<HtmlDocument>>,
    node_handles: Weak<RefCell<NodeHandleMap>>,
    brand: Function,
    revalidate: Function,
    wrapper: Function,
    peek: Option<Function>,
}

impl DomSource {
    fn with_doc<R>(&self, run: impl FnOnce(&HtmlDocument) -> Option<R>) -> Option<R> {
        let doc = self.doc.upgrade()?;
        let doc = doc.try_borrow().ok()?;
        run(&doc)
    }

    fn resolve(&self, external: u32) -> Option<NodeId> {
        let handles = self.node_handles.upgrade()?;
        let handles = handles.try_borrow().ok()?;
        handles.resolve(external)
    }

    fn external(&self, internal: NodeId) -> Option<u32> {
        let handles = self.node_handles.upgrade()?;
        let mut handles = handles.try_borrow_mut().ok()?;
        Some(handles.external_for(internal))
    }

    fn with_node<R>(
        &self,
        external: u32,
        run: impl FnOnce(&HtmlDocument, NodeId) -> Option<R>,
    ) -> Option<R> {
        let internal = self.resolve(external)?;
        self.with_doc(|doc| run(doc, internal))
    }

    fn brand_handle(&self, vm: &mut Vm, handle: HostHandle) -> i32 {
        let Some(shared) = current_shared() else {
            return -1;
        };
        let Some(object) = shared.borrow().lookup(handle.raw()) else {
            return -1;
        };
        let outcome = {
            let Some(_swap) = VmSwap::enter(vm, shared.clone()) else {
                return i32::MIN;
            };
            self.brand.call1(&JsValue::NULL, &object)
        };
        outcome
            .ok()
            .and_then(|value| value.as_f64())
            .map(|value| value as i32)
            .unwrap_or(-1)
    }
}

fn is_ascii_lower_eq(name: &str, expected: &str) -> bool {
    name.len() == expected.len()
        && name
            .bytes()
            .zip(expected.bytes())
            .all(|(a, b)| a.to_ascii_lowercase() == b)
}

fn name_matches(name: &str, expected: &str, html: bool) -> bool {
    if html {
        is_ascii_lower_eq(name, expected)
    } else {
        name == expected
    }
}

fn qualified_matches(name: &str, prefix: &str, local: &str, html: bool) -> bool {
    let colon = prefix.len();
    let (Some(head), Some(rest)) = (name.get(..colon), name.get(colon + 1..)) else {
        return false;
    };
    name.as_bytes().get(colon) == Some(&b':')
        && name_matches(head, prefix, html)
        && name_matches(rest, local, html)
}

fn attr_lookup(doc: &HtmlDocument, nid: NodeId, name: &str) -> Option<Option<String>> {
    let node = doc.get_node(nid)?;
    let NodeData::Element(data) = &node.data else {
        return None;
    };
    let html = *data.namespace() == ns!(html);
    for attr in data.attrs.iter() {
        let local = &*attr.name.local;
        let matches = match attr.prefix() {
            Some(prefix) => qualified_matches(name, prefix, local, html),
            None => name_matches(name, local, html),
        };
        if matches {
            return Some(Some(attr.value.to_string()));
        }
    }
    Some(None)
}

fn node_name(doc: &HtmlDocument, nid: NodeId) -> Option<String> {
    let node = doc.get_node(nid)?;
    let NodeData::Element(data) = &node.data else {
        return None;
    };
    let local = &*data.name.local;
    let prefix = data.prefix().map(|p| &**p);
    let html = *data.namespace() == ns!(html);
    let qname = match prefix {
        Some(prefix) => format!("{prefix}:{local}"),
        None => local.to_owned(),
    };
    Some(if html {
        qname.to_ascii_uppercase()
    } else {
        qname
    })
}

fn node_type(doc: &HtmlDocument, nid: NodeId) -> Option<u8> {
    Some(match &doc.get_node(nid)?.data {
        NodeData::Document(_) => 9,
        NodeData::ShadowRoot(_) => 11,
        NodeData::Comment { .. } => 8,
        NodeData::Text(_) => 3,
        NodeData::Element(_) | NodeData::AnonymousBlock(_) => 1,
    })
}

fn collect_text(doc: &HtmlDocument, root: NodeId) -> Option<String> {
    let mut out = String::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let node = doc.get_node(id)?;
        match &node.data {
            NodeData::Text(text) => out.push_str(&text.content),
            NodeData::Comment { .. } => {}
            _ => {
                let children = node.children();
                for child in children.iter().rev() {
                    stack.push(child);
                }
            }
        }
    }
    Some(out)
}

fn child_of(doc: &HtmlDocument, nid: NodeId, last: bool) -> Option<Option<NodeId>> {
    let node = doc.get_node(nid)?;
    let children = node.children();
    Some(if last {
        children.last()
    } else {
        children.first()
    })
}

fn sibling_of(doc: &HtmlDocument, nid: NodeId, next: bool) -> Option<Option<NodeId>> {
    let node = doc.get_node(nid)?;
    let parent = node.parent_id()?;
    let parent = doc.get_node(parent)?;
    let children = parent.children();
    // `child_index` remembers positions, so walking all siblings does not search the list again
    // for each one.
    let index = node.child_index()?;
    let sibling = if next {
        index.checked_add(1)
    } else {
        index.checked_sub(1)
    };
    Some(sibling.and_then(|sibling| children.get(sibling)))
}

fn peek_triple(value: &JsValue, brand: &mut Option<i32>, mask: &mut u32) -> Option<JsValue> {
    let array: &js_sys::Array = value.unchecked_ref();
    let wrapper = array.get(0);
    if !wrapper.is_object() {
        return None;
    }
    let verdict = array.get(1).as_f64().unwrap_or(-1.0) as i32;
    if verdict >= 0 {
        *brand = Some(verdict);
    }
    *mask = array.get(2).as_f64().map_or(u32::MAX, |value| value as u32);
    Some(wrapper)
}

impl crate::js::wind_dom_fastpath::FastPathSource for DomSource {
    fn brand(&mut self, vm: &mut Vm, handle: HostHandle) -> i32 {
        self.brand_handle(vm, handle)
    }

    fn revalidate(&mut self, vm: &mut Vm, op: u8) -> u32 {
        let Some(shared) = current_shared() else {
            return u32::MAX;
        };
        let outcome = {
            let Some(_swap) = VmSwap::enter(vm, shared.clone()) else {
                return u32::MAX;
            };
            self.revalidate
                .call1(&JsValue::NULL, &JsValue::from_f64(f64::from(op)))
        };
        outcome
            .ok()
            .and_then(|value| value.as_f64())
            .map(|value| value as u32)
            .unwrap_or(u32::MAX)
    }

    fn node_type(&self, node: u32) -> Option<u8> {
        self.with_node(node, node_type)
    }

    fn node_name(&self, node: u32) -> Option<String> {
        self.with_node(node, node_name)
    }

    fn attribute(&self, node: u32, name: &str) -> Option<Option<String>> {
        self.with_node(node, |doc, nid| attr_lookup(doc, nid, name))
    }

    fn text(&self, node: u32) -> Option<Option<String>> {
        self.with_node(node, |doc, nid| collect_text(doc, nid).map(Some))
    }

    fn parent(&self, node: u32) -> Option<Option<u32>> {
        let parent = self.with_node(node, |doc, nid| Some(doc.get_node(nid)?.parent_id()))?;
        match parent {
            Some(id) => Some(self.external(id)),
            None => Some(None),
        }
    }

    fn first_child(&self, node: u32) -> Option<Option<u32>> {
        self.child_result(node, false)
    }

    fn last_child(&self, node: u32) -> Option<Option<u32>> {
        self.child_result(node, true)
    }

    fn next_sibling(&self, node: u32) -> Option<Option<u32>> {
        self.sibling_result(node, true)
    }

    fn previous_sibling(&self, node: u32) -> Option<Option<u32>> {
        self.sibling_result(node, false)
    }

    fn wrap_node(&mut self, vm: &mut Vm, node: u32) -> Option<WrappedNode> {
        let shared = current_shared()?;
        let id = JsValue::from_f64(f64::from(node));
        let epoch = crate::js::wind_dom_fastpath::fastpath_epoch();
        let peeked = match self.peek.as_ref() {
            Some(peek) => {
                crate::js::wind_dom_fastpath::count_peek();
                let epoch_js = JsValue::from_f64(epoch as f64);
                let outcome = {
                    let _swap = VmSwap::enter(vm, shared.clone())?;
                    peek.call2(&JsValue::NULL, &id, &epoch_js)
                };
                outcome.ok().filter(JsValue::is_object)
            }
            None => None,
        };
        let mut brand = None;
        let mut shadow_mask = 0u32;
        let mut minted = peeked.and_then(|value| peek_triple(&value, &mut brand, &mut shadow_mask));
        let mut ran_js = false;
        if minted.is_none() {
            crate::js::wind_dom_fastpath::count_wrapper();
            ran_js = true;
            let outcome = {
                let _swap = VmSwap::enter(vm, shared.clone())?;
                self.wrapper.call1(&JsValue::NULL, &id)
            };
            minted = outcome.ok().filter(JsValue::is_object);
        }
        let v8 = minted?;
        crate::js::wind_dom_fastpath::count_v8_to_wind();
        let value = v8_to_wind(vm, &shared, &v8);
        Some(WrappedNode {
            value,
            ran_js,
            brand,
            shadow_mask,
        })
    }
}

impl DomSource {
    fn child_result(&self, node: u32, last: bool) -> Option<Option<u32>> {
        let child = self.with_node(node, |doc, nid| child_of(doc, nid, last))?;
        match child {
            Some(id) => Some(self.external(id)),
            None => Some(None),
        }
    }

    fn sibling_result(&self, node: u32, next: bool) -> Option<Option<u32>> {
        let sibling = self.with_node(node, |doc, nid| sibling_of(doc, nid, next))?;
        match sibling {
            Some(id) => Some(self.external(id)),
            None => Some(None),
        }
    }
}
