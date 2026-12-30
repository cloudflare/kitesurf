// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM fast-path source binding Wave node data to the V8 shim callbacks.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use js_sys::Function;
use wasm_bindgen::{JsCast, JsValue};
use wave_dom::{Document, NodeId};
use wind::host::HostHandle;
use wind::vm::Vm;

use super::convert::v8_to_wind;
use super::handles::{SharedRef, VmSwap};
use crate::js::wind_dom_fastpath::WrappedNode;
use crate::wave_doc::WaveDoc;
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
    doc: Weak<RefCell<WaveDoc>>,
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
    doc: Weak<RefCell<WaveDoc>>,
    node_handles: Weak<RefCell<NodeHandleMap>>,
    brand: Function,
    revalidate: Function,
    wrapper: Function,
    peek: Option<Function>,
}

impl DomSource {
    fn with_doc<R>(&self, run: impl FnOnce(&Document) -> Option<R>) -> Option<R> {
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
        run: impl FnOnce(&Document, NodeId) -> Option<R>,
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

fn attr_lookup(doc: &Document, nid: NodeId, name: &str) -> Option<Option<String>> {
    let data = doc.element(nid)?;
    let html = data.ns().is_html();
    let pool = doc.attr_pool();
    let attrs = pool.attrs(data);
    for (index, attr) in attrs.iter().enumerate() {
        let local = &**pool.names.name(attr.name);
        let prefix = doc.attr_prefix(nid, index).map(|prefix| &**prefix);
        let matches = match prefix {
            Some(prefix) => qualified_matches(name, prefix, local, html),
            None => name_matches(name, local, html),
        };
        if matches {
            return Some(Some(doc.strings().get(attr.value).to_string()));
        }
    }
    Some(None)
}

fn node_name(doc: &Document, nid: NodeId) -> Option<String> {
    let data = doc.element(nid)?;
    let local: &str = doc.tag_name(data);
    let prefix = data.prefix().map(|prefix| &**prefix);
    let html = data.ns().is_html();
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

fn node_type(doc: &Document, nid: NodeId) -> Option<u8> {
    Some(match doc.links(nid)?.kind {
        wave_dom::NodeKind::Document => 9,
        wave_dom::NodeKind::ShadowRoot => 11,
        wave_dom::NodeKind::Comment => 8,
        wave_dom::NodeKind::Text => 3,
        wave_dom::NodeKind::Element => 1,
        wave_dom::NodeKind::DocumentType => 10,
        wave_dom::NodeKind::ProcessingInstruction => 7,
    })
}

fn child_of(doc: &Document, nid: NodeId, last: bool) -> Option<Option<NodeId>> {
    let links = doc.links(nid)?;
    Some(if last {
        doc.last_child(nid)
    } else {
        links.first_child()
    })
}

fn sibling_of(doc: &Document, nid: NodeId, next: bool) -> Option<Option<NodeId>> {
    let links = doc.links(nid)?;
    if links.kind == wave_dom::NodeKind::ShadowRoot {
        return None;
    }
    if links.parent.is_none() {
        return Some(None);
    }
    Some(crate::dom::tree::adjacent_sibling(doc, nid, next, false))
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
        self.with_node(node, |doc, nid| {
            doc.links(nid)?;
            Some(Some(doc.text_content(nid)))
        })
    }

    fn parent(&self, node: u32) -> Option<Option<u32>> {
        let parent = self.with_node(node, |doc, nid| Some(doc.links(nid)?.parent))?;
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
