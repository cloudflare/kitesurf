// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylo 0.25 DOM bridge, single-threaded style resolution, and selector queries.

#![allow(unsafe_code)]

use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ptr::NonNull;

use markup5ever::{local_name, ns, LocalName as M5LocalName, Namespace as M5Namespace};
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::bloom::BLOOM_HASH_MASK;
use selectors::matching::{ElementSelectorFlags, MatchingContext, VisitedHandlingMode};
use selectors::sink::Push;
use selectors::OpaqueElement;
use servo_arc::{Arc as ServoArc, ArcBorrow};
use style::applicable_declarations::ApplicableDeclarationBlock;
use style::bloom::each_relevant_element_hash;
use style::context::{RegisteredSpeculativePainter, RegisteredSpeculativePainters, SharedStyleContext};
use style::data::{ElementDataMut, ElementDataRef};
use style::dom::{LayoutIterator, NodeInfo, OpaqueNode, TDocument, TElement, TNode, TShadowRoot};
use style::dom_apis::{
    element_matches, query_selector as stylo_query_selector, MayUseInvalidation, QueryAll,
    QueryFirst, QuerySelectorAllResult, SelectorQuery,
};
use style::driver::traverse_dom;
use style::global_style_data::GLOBAL_STYLE_DATA;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::properties::{parse_style_attribute, ComputedValues, PropertyDeclarationBlock};
use style::rule_tree::{CascadeLevel, CascadeOrigin, StyleSourceBorrow};
use style::selector_parser::{
    NonTSPseudoClass, PseudoElement, SelectorImpl, SelectorParser, SnapshotMap,
};
use style::servo::animation::DocumentAnimationSet;
use style::shared_lock::{Locked, StylesheetGuards};
use style::stylesheets::layer_rule::LayerOrder;
use style::stylesheets::CssRuleType;
use style::thread_state::{self, ThreadState};
use style::traversal::{recalc_style_at, DomTraversal};
use style::traversal_flags::TraversalFlags;
use style::values::{AtomIdent, AtomString};
use style::Atom;
use stylo_dom::ElementState;

use crate::element::{
    ElementData, NamespaceId, EL_HAS_EXPORTPARTS, EL_HAS_PART, EL_HAS_PRES_HINTS,
    EL_HAS_STYLE_ATTR, EL_IS_LINK,
};
use crate::{Damage, Document, NodeId, NodeKind};

static NS_ALL: [M5Namespace; 7] = [
    ns!(html),
    ns!(svg),
    ns!(mathml),
    ns!(xlink),
    ns!(xml),
    ns!(xmlns),
    ns!(),
];

thread_local! {
    static HINT_BLOCKS: RefCell<Vec<ServoArc<Locked<PropertyDeclarationBlock>>>> =
        const { RefCell::new(Vec::new()) };
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static CURRENT_DOC: Cell<*const Document> = const { Cell::new(std::ptr::null()) };
}

#[cfg(target_arch = "wasm32")]
static CURRENT_DOC: std::sync::atomic::AtomicPtr<Document> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

#[cfg(target_arch = "wasm32")]
#[inline]
fn current_doc_ptr() -> *const Document {
    CURRENT_DOC.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(target_arch = "wasm32")]
#[inline]
fn set_current_doc_ptr(ptr: *const Document) -> *const Document {
    CURRENT_DOC.swap(ptr.cast_mut(), std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn current_doc_ptr() -> *const Document {
    CURRENT_DOC.with(|cell| cell.get())
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn set_current_doc_ptr(ptr: *const Document) -> *const Document {
    CURRENT_DOC.with(|cell| cell.replace(ptr))
}

struct DocGuard(*const Document);

impl DocGuard {
    fn set(doc: &Document) -> Self {
        let previous = set_current_doc_ptr(doc as *const Document);
        Self(previous)
    }
}

impl Drop for DocGuard {
    fn drop(&mut self) {
        set_current_doc_ptr(self.0);
    }
}

/// Pointer-sized Stylo node handle (required by Stylo's StyleSharingCandidate size check).
#[derive(Clone, Copy)]
pub struct WaveNode<'a> {
    raw: usize,
    marker: PhantomData<&'a Document>,
}

#[inline(always)]
fn handle<'a>(id: NodeId) -> WaveNode<'a> {
    WaveNode {
        raw: id.index() as usize,
        marker: PhantomData,
    }
}

impl PartialEq for WaveNode<'_> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for WaveNode<'_> {}

impl Hash for WaveNode<'_> {
    #[inline(always)]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

impl fmt::Debug for WaveNode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaveNode")
            .field("id", &self.node_id())
            .finish()
    }
}

impl<'a> WaveNode<'a> {
    #[inline(always)]
    fn doc(&self) -> &'a Document {
        let ptr = current_doc_ptr();
        // SAFETY: public entry points pin the document in CURRENT_DOC for the
        // whole call and WaveNode handles never escape that call.
        unsafe { &*ptr }
    }

    #[inline(always)]
    fn node_id(&self) -> NodeId {
        NodeId::from_index(self.raw as u32).expect("WaveNode index must fit in NodeId")
    }

    #[inline(always)]
    fn element(&self) -> Option<&'a ElementData> {
        self.doc().element(self.node_id())
    }

    #[inline(always)]
    fn links(&self) -> Option<&'a crate::TreeLinks> {
        self.doc().links(self.node_id())
    }

    #[inline(always)]
    fn kind(&self) -> Option<NodeKind> {
        self.links().map(|links| links.kind)
    }

    #[inline(always)]
    fn node(&self, id: NodeId) -> Self {
        handle(id)
    }

    fn link(&self, pick: fn(&crate::TreeLinks) -> Option<NodeId>) -> Option<Self> {
        pick(self.links()?).map(|id| self.node(id))
    }

    fn element_lang(&self) -> Option<&'a str> {
        let doc = self.doc();
        let mut cur = Some(self.node_id());
        while let Some(id) = cur {
            if let Some(el) = doc.element(id) {
                if let Some(v) = el.attr_ns(
                    &doc.attr_pool,
                    &doc.strings,
                    &local_name!("lang"),
                    NamespaceId::Xml,
                ) {
                    return Some(v);
                }
                if matches!(
                    el.ns,
                    NamespaceId::Html | NamespaceId::Svg | NamespaceId::MathMl
                ) {
                    if let Some(v) = el.attr(&doc.attr_pool, &doc.strings, &local_name!("lang")) {
                        return Some(v);
                    }
                }
            }
            cur = doc.links(id).and_then(|links| links.parent);
        }
        None
    }

    fn hint_css(&self) -> Option<String> {
        let el = self.element()?;
        if !el.ns.is_html() {
            return None;
        }
        let doc = self.doc();
        let mut css = String::new();
        for (attr, prop) in [("width", "width"), ("height", "height")] {
            if let Some(v) = doc.attr(self.node_id(), &M5LocalName::from(attr)) {
                let unit = if v.ends_with('%') { "" } else { "px" };
                css.push_str(&format!("{prop}:{v}{unit};"));
            }
        }
        if let Some(v) = doc.attr(self.node_id(), &local_name!("bgcolor")) {
            css.push_str(&format!("background-color:{v};"));
        }
        if let Some(v) = doc.attr(self.node_id(), &local_name!("align")) {
            let v = v.to_ascii_lowercase();
            if matches!(v.as_str(), "left" | "right" | "center") {
                css.push_str(&format!("text-align:{v};"));
            }
        }
        if doc.attr(self.node_id(), &local_name!("hidden")).is_some() {
            css.push_str("display:none;");
        }
        (!css.is_empty()).then_some(css)
    }
}

fn namespace_atom(ns: NamespaceId) -> &'static M5Namespace {
    &NS_ALL[ns as usize]
}

fn push_hint_block<'a, V>(doc: &Document, css: &str, hints: &mut V)
where
    V: Push<ApplicableDeclarationBlock<'a>>,
{
    let block = parse_style_attribute(
        css,
        &doc.url_extra_data,
        None,
        doc.quirks_mode(),
        CssRuleType::Style,
    );
    if block.is_empty() {
        return;
    }
    let arc = ServoArc::new(doc.shared_lock.wrap(block));
    let ptr: *const Locked<PropertyDeclarationBlock> = &*arc;
    HINT_BLOCKS.with(|blocks| blocks.borrow_mut().push(arc));
    // SAFETY: the arena owns the Arc until the next resolve_styles, which takes
    // &mut Document and so cannot overlap a live ApplicableDeclarationBlock.
    let borrow = unsafe { ArcBorrow::from_ref(&*ptr) };
    hints.push(ApplicableDeclarationBlock::from_declarations(
        StyleSourceBorrow::from_declarations(borrow),
        CascadeLevel::new(CascadeOrigin::PresHints),
        LayerOrder::root(),
    ));
}

#[rustfmt::skip]
impl<'a> NodeInfo for WaveNode<'a> {
    fn is_element(&self) -> bool { self.kind() == Some(NodeKind::Element) }
    fn is_text_node(&self) -> bool { self.kind() == Some(NodeKind::Text) }
}

#[rustfmt::skip]
impl<'a> TDocument for WaveNode<'a> {
    type ConcreteNode = WaveNode<'a>;
    fn as_node(&self) -> Self::ConcreteNode { *self }
    fn is_html_document(&self) -> bool { !self.doc().is_xml() }
    fn quirks_mode(&self) -> style::context::QuirksMode { self.doc().quirks_mode() }
    fn shared_lock(&self) -> &style::shared_lock::SharedRwLock { self.doc().shared_lock() }
}

#[rustfmt::skip]
impl<'a> TShadowRoot for WaveNode<'a> {
    type ConcreteNode = WaveNode<'a>;
    fn as_node(&self) -> Self::ConcreteNode { *self }
    fn host(&self) -> <Self::ConcreteNode as TNode>::ConcreteElement {
        let host = self.doc().shadow_root_data(self.node_id()).expect("host on non-shadow-root").host;
        self.node(host)
    }
    fn style_data<'b>(&self) -> Option<&'b style::stylist::CascadeData> where Self: 'b { None }
}

#[inline]
fn flat_parent_element(doc: &Document, id: NodeId) -> Option<NodeId> {
    if !doc.has_shadow_roots() && doc.assigned_slot.is_empty() {
        let parent = doc.links(id)?.parent?;
        return (doc.links(parent)?.kind == NodeKind::Element).then_some(parent);
    }
    if !doc.assigned_slot.is_empty() {
        if let Some(&slot) = doc.assigned_slot.get(&id) {
            return Some(slot);
        }
    }
    let parent = doc.links(id)?.parent?;
    match doc.links(parent)?.kind {
        NodeKind::ShadowRoot => doc.shadow_root_data(parent).map(|data| data.host),
        NodeKind::Element => Some(parent),
        _ => None,
    }
}

pub struct TraversalChildren<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
    assigned: Option<(&'a [NodeId], usize)>,
}

impl<'a> Iterator for TraversalChildren<'a> {
    type Item = WaveNode<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if let Some((nodes, index)) = &mut self.assigned {
            let id = *nodes.get(*index)?;
            *index += 1;
            return Some(handle(id));
        }
        let id = self.next?;
        self.next = self.doc.links(id).and_then(|links| links.next_sibling);
        Some(handle(id))
    }
}

#[rustfmt::skip]
impl<'a> TNode for WaveNode<'a> {
    type ConcreteElement = WaveNode<'a>;
    type ConcreteDocument = WaveNode<'a>;
    type ConcreteShadowRoot = WaveNode<'a>;
    #[inline] fn parent_node(&self) -> Option<Self> { self.link(|l| l.parent) }
    #[inline] fn first_child(&self) -> Option<Self> { self.link(|l| l.first_child) }
    #[inline] fn last_child(&self) -> Option<Self> { self.doc().last_child(self.node_id()).map(|id| self.node(id)) }
    #[inline] fn prev_sibling(&self) -> Option<Self> { self.doc().prev_sibling(self.node_id()).map(|id| self.node(id)) }
    #[inline] fn next_sibling(&self) -> Option<Self> { self.link(|l| l.next_sibling) }
    fn owner_doc(&self) -> Self::ConcreteDocument { self.node(self.doc().root()) }
    fn is_in_document(&self) -> bool { true }
    #[inline] fn traversal_parent(&self) -> Option<Self::ConcreteElement> {
        flat_parent_element(self.doc(), self.node_id()).map(|id| self.node(id))
    }
    fn opaque(&self) -> OpaqueNode { OpaqueNode(self.node_id().raw() as usize) }
    fn debug_id(self) -> usize { self.node_id().raw() as usize }
    fn as_element(&self) -> Option<Self::ConcreteElement> {
        (self.kind() == Some(NodeKind::Element)).then_some(*self)
    }
    fn as_document(&self) -> Option<Self::ConcreteDocument> {
        (self.kind() == Some(NodeKind::Document)).then_some(*self)
    }
    fn as_shadow_root(&self) -> Option<Self::ConcreteShadowRoot> {
        (self.kind() == Some(NodeKind::ShadowRoot)).then_some(*self)
    }
}

#[rustfmt::skip]
impl<'a> selectors::Element for WaveNode<'a> {
    type Impl = SelectorImpl;
    fn opaque(&self) -> OpaqueElement {
        let raw = self.node_id().raw() as usize;
        OpaqueElement::from_ptr(NonNull::new(raw as *mut ()).expect("node id is non-zero"))
    }
    fn parent_element(&self) -> Option<Self> { self.parent_node().and_then(|node| node.as_element()) }
    fn parent_node_is_shadow_root(&self) -> bool {
        self.parent_node().is_some_and(|node| node.kind() == Some(NodeKind::ShadowRoot))
    }
    fn assigned_slot(&self) -> Option<Self> {
        let doc = self.doc();
        if doc.assigned_slot.is_empty() {
            return None;
        }
        doc.assigned_slot.get(&self.node_id()).copied().map(|id| self.node(id))
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        TElement::containing_shadow(self).map(|root| TShadowRoot::host(&root))
    }
    fn is_pseudo_element(&self) -> bool { false }
    fn prev_sibling_element(&self) -> Option<Self> {
        let mut cur = self.prev_sibling();
        while let Some(node) = cur {
            if node.is_element() { return Some(node); }
            cur = node.prev_sibling();
        }
        None
    }
    fn next_sibling_element(&self) -> Option<Self> {
        let mut cur = self.next_sibling();
        while let Some(node) = cur {
            if node.is_element() { return Some(node); }
            cur = node.next_sibling();
        }
        None
    }
    fn first_element_child(&self) -> Option<Self> {
        let mut cur = self.first_child();
        while let Some(node) = cur {
            if node.is_element() { return Some(node); }
            cur = node.next_sibling();
        }
        None
    }
    fn is_html_element_in_html_document(&self) -> bool {
        self.element().is_some_and(|el| el.ns.is_html()) && !self.doc().is_xml()
    }
    #[inline] fn has_local_name(&self, local_name: &M5LocalName) -> bool {
        self.element().is_some_and(|el| &el.local_name == local_name)
    }
    #[inline] fn has_namespace(&self, ns: &M5Namespace) -> bool {
        self.element().is_some_and(|el| namespace_atom(el.ns) == ns)
    }
    fn is_same_type(&self, other: &Self) -> bool {
        let (Some(a), Some(b)) = (self.element(), other.element()) else { return false; };
        a.local_name == b.local_name && a.ns == b.ns
    }
    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&style::Namespace>,
        local_name: &style::LocalName,
        operation: &AttrSelectorOperation<&AtomString>,
    ) -> bool {
        let Some(el) = self.element() else { return false; };
        let doc = self.doc();
        el.attrs(&doc.attr_pool).iter().any(|attr| {
            if attr.local != local_name.0 { return false; }
            let ns_matches = match ns {
                NamespaceConstraint::Any => true,
                NamespaceConstraint::Specific(expected) => attr.ns.to_markup5ever() == expected.0,
            };
            ns_matches && operation.eval_str(doc.strings.get(attr.value))
        })
    }
    fn match_non_ts_pseudo_class(
        &self,
        pseudo_class: &NonTSPseudoClass,
        _context: &mut MatchingContext<SelectorImpl>,
    ) -> bool {
        let state = self.element().map_or(ElementState::empty(), |el| el.state);
        match pseudo_class {
            NonTSPseudoClass::Active => state.contains(ElementState::ACTIVE),
            NonTSPseudoClass::AnyLink => state.intersects(ElementState::VISITED_OR_UNVISITED),
            NonTSPseudoClass::Checked => state.contains(ElementState::CHECKED),
            NonTSPseudoClass::Disabled => state.contains(ElementState::DISABLED),
            NonTSPseudoClass::Enabled => state.contains(ElementState::ENABLED),
            NonTSPseudoClass::Focus => state.contains(ElementState::FOCUS),
            NonTSPseudoClass::Hover => state.contains(ElementState::HOVER),
            NonTSPseudoClass::Link => state.contains(ElementState::UNVISITED),
            NonTSPseudoClass::Target => state.contains(ElementState::URLTARGET),
            NonTSPseudoClass::Lang(lang) => {
                let arg = lang.as_ref();
                !arg.is_empty()
                    && self.element_lang().is_some_and(|lang| {
                        let (l, a) = (lang.as_bytes(), arg.as_bytes());
                        l.eq_ignore_ascii_case(a)
                            || (l.len() > a.len() && l[a.len()] == b'-' && l[..a.len()].eq_ignore_ascii_case(a))
                    })
            }
            _ => false,
        }
    }
    fn match_pseudo_element(
        &self,
        _pe: &PseudoElement,
        _context: &mut MatchingContext<SelectorImpl>,
    ) -> bool { false }
    fn apply_selector_flags(&self, _flags: ElementSelectorFlags) {}
    #[inline] fn is_link(&self) -> bool {
        self.element().is_some_and(|el| el.flags & EL_IS_LINK != 0)
    }
    fn is_html_slot_element(&self) -> bool {
        self.element().is_some_and(|el| el.ns.is_html() && &*el.local_name == "slot")
    }
    fn has_id(&self, id: &AtomIdent, case_sensitivity: CaseSensitivity) -> bool {
        let doc = self.doc();
        let Some(el_id) = self
            .element()
            .and_then(|el| el.id_str(&doc.attr_pool, &doc.strings))
        else {
            return false;
        };
        let expected: &str = &id.0;
        case_sensitivity.eq(el_id.as_bytes(), expected.as_bytes())
    }
    fn has_class(&self, search_name: &AtomIdent, case_sensitivity: CaseSensitivity) -> bool {
        let Some(el) = self.element() else { return false; };
        let expected: &str = &search_name.0;
        el.classes(&self.doc().attr_pool).iter().any(|class| {
            let class_str: &str = &class.0;
            match case_sensitivity {
                CaseSensitivity::CaseSensitive => class_str == expected,
                CaseSensitivity::AsciiCaseInsensitive => class_str.eq_ignore_ascii_case(expected),
            }
        })
    }
    fn has_custom_state(&self, _name: &AtomIdent) -> bool { false }
    fn imported_part(&self, _name: &AtomIdent) -> Option<AtomIdent> { None }
    fn is_part(&self, _name: &AtomIdent) -> bool { false }
    fn is_empty(&self) -> bool {
        let doc = self.doc();
        let mut child = self.links().and_then(|links| links.first_child);
        while let Some(id) = child {
            let Some(links) = doc.links(id) else { return true; };
            let content = links.kind == NodeKind::Element
                || (links.kind == NodeKind::Text && doc.text(id).is_some_and(|t| !t.is_empty()));
            if content { return false; }
            child = links.next_sibling;
        }
        true
    }
    fn is_root(&self) -> bool {
        self.parent_node().is_some_and(|parent| parent.kind() == Some(NodeKind::Document))
    }
    fn add_element_unique_hashes(&self, filter: &mut selectors::bloom::BloomFilter) -> bool {
        each_relevant_element_hash(*self, |hash| filter.insert_hash(hash & BLOOM_HASH_MASK));
        true
    }
}

#[rustfmt::skip]
impl<'doc> TElement for WaveNode<'doc> {
    type ConcreteNode = WaveNode<'doc>;
    type TraversalChildrenIterator = TraversalChildren<'doc>;
    fn as_node(&self) -> Self::ConcreteNode { *self }
    #[inline] fn traversal_children(&self) -> LayoutIterator<Self::TraversalChildrenIterator> {
        let doc = self.doc();
        let Some(el) = self.element() else {
            return LayoutIterator(TraversalChildren { doc, next: None, assigned: None });
        };
        if !doc.has_shadow_roots() && doc.slot_assignments.is_empty() {
            let next = doc.links(self.node_id()).and_then(|links| links.first_child);
            return LayoutIterator(TraversalChildren { doc, next, assigned: None });
        }
        if let Some(shadow) = el.shadow_root() {
            let next = doc.links(shadow).and_then(|links| links.first_child);
            return LayoutIterator(TraversalChildren { doc, next, assigned: None });
        }
        if el.ns.is_html() && &*el.local_name == "slot" {
            if let Some(nodes) = doc.slot_assignments.get(&self.node_id()).filter(|n| !n.is_empty()) {
                let assigned = Some((nodes.as_slice(), 0));
                return LayoutIterator(TraversalChildren { doc, next: None, assigned });
            }
        }
        let next = doc.links(self.node_id()).and_then(|links| links.first_child);
        LayoutIterator(TraversalChildren { doc, next, assigned: None })
    }
    #[inline] fn is_html_element(&self) -> bool { self.element().is_some_and(|el| el.ns.is_html()) }
    #[inline] fn is_mathml_element(&self) -> bool { self.element().is_some_and(|el| el.ns == NamespaceId::MathMl) }
    #[inline] fn is_svg_element(&self) -> bool { self.element().is_some_and(|el| el.ns.is_svg()) }
    fn inheritance_parent(&self) -> Option<Self> { TNode::traversal_parent(self) }
    #[inline] fn style_attribute(&self) -> Option<ArcBorrow<'_, Locked<PropertyDeclarationBlock>>> {
        self.element()?.inline_style().map(|arc| arc.borrow_arc())
    }
    fn animation_rule(&self, _context: &SharedStyleContext) -> Option<ServoArc<Locked<PropertyDeclarationBlock>>> { None }
    fn transition_rule(&self, _context: &SharedStyleContext) -> Option<ServoArc<Locked<PropertyDeclarationBlock>>> { None }
    #[inline] fn state(&self) -> ElementState {
        self.element().map_or(ElementState::empty(), |el| el.state)
    }
    #[inline] fn has_part_attr(&self) -> bool { self.element().is_some_and(|el| el.flags & EL_HAS_PART != 0) }
    #[inline] fn exports_any_part(&self) -> bool { self.element().is_some_and(|el| el.flags & EL_HAS_EXPORTPARTS != 0) }
    #[inline] fn id(&self) -> Option<&Atom> { None }
    #[inline] fn id_str(&self) -> Option<&str> {
        let el = self.element()?;
        let doc = self.doc();
        el.id_str(&doc.attr_pool, &doc.strings)
    }
    #[inline] fn class_slice(&self) -> Option<&[AtomIdent]> {
        let el = self.element()?;
        Some(el.classes(&self.doc().attr_pool))
    }
    fn each_class<F>(&self, mut callback: F) where F: FnMut(&AtomIdent) {
        if let Some(el) = self.element() {
            for class in el.classes(&self.doc().attr_pool) { callback(class); }
        }
    }
    fn each_custom_state<F>(&self, _callback: F) where F: FnMut(&AtomIdent) {}
    fn each_attr_name<F>(&self, mut callback: F) where F: FnMut(&style::LocalName) {
        if let Some(el) = self.element() {
            for attr in el.attrs(&self.doc().attr_pool) { callback(style::LocalName::cast(&attr.local)); }
        }
    }
    fn has_dirty_descendants(&self) -> bool { false }
    fn has_snapshot(&self) -> bool { false }
    fn handled_snapshot(&self) -> bool { false }
    unsafe fn set_handled_snapshot(&self) {}
    unsafe fn set_dirty_descendants(&self) {}
    unsafe fn unset_dirty_descendants(&self) {}
    fn store_children_to_process(&self, _n: isize) {}
    fn did_process_child(&self) -> isize { 0 }
    #[inline] unsafe fn ensure_data(&self) -> ElementDataMut<'_> {
        self.element().expect("ensure_data on non-element").stylo_data.borrow_mut()
    }
    unsafe fn clear_data(&self) {
        if let Some(el) = self.element() {
            *el.stylo_data.borrow_mut() = style::data::ElementData::default();
        }
    }
    #[inline] fn has_data(&self) -> bool { true }
    #[inline] fn borrow_data(&self) -> Option<ElementDataRef<'_>> {
        Some(self.element()?.stylo_data.borrow())
    }
    #[inline] fn mutate_data(&self) -> Option<ElementDataMut<'_>> {
        Some(self.element()?.stylo_data.borrow_mut())
    }
    fn skip_item_display_fixup(&self) -> bool { false }
    fn may_have_animations(&self) -> bool { false }
    fn set_may_have_animations(&self) {}
    fn has_animations(&self, _context: &SharedStyleContext) -> bool { false }
    fn has_css_animations(&self, _context: &SharedStyleContext, _pseudo_element: Option<PseudoElement>) -> bool { false }
    fn has_css_transitions(&self, _context: &SharedStyleContext, _pseudo_element: Option<PseudoElement>) -> bool { false }
    #[inline] fn shadow_root(&self) -> Option<<Self::ConcreteNode as TNode>::ConcreteShadowRoot> {
        self.element().and_then(|el| el.shadow_root()).map(|id| self.node(id))
    }
    #[inline] fn containing_shadow(&self) -> Option<<Self::ConcreteNode as TNode>::ConcreteShadowRoot> {
        let doc = self.doc();
        if !doc.has_shadow_roots() {
            return None;
        }
        let mut cur = self.links().and_then(|links| links.parent);
        while let Some(id) = cur {
            let links = doc.links(id)?;
            if links.kind == NodeKind::ShadowRoot { return Some(self.node(id)); }
            cur = links.parent;
        }
        None
    }
    fn get_attr(&self, attr: &style::LocalName, namespace: &style::Namespace) -> Option<String> {
        let el = self.element()?;
        let doc = self.doc();
        let ns = NamespaceId::from_markup5ever(&namespace.0);
        el.attrs(&doc.attr_pool)
            .iter()
            .find(|entry| entry.local == attr.0 && entry.ns == ns)
            .map(|entry| doc.strings.get(entry.value).to_owned())
    }
    fn lang_attr(&self) -> Option<AtomString> { None }
    fn match_element_lang(
        &self,
        _override_lang: Option<Option<style::selector_parser::AttrValue>>,
        _value: &style::selector_parser::Lang,
    ) -> bool { false }
    fn is_html_document_body_element(&self) -> bool {
        self.local_name() == &local_name!("body")
            && self.parent_node().and_then(|parent| parent.as_element())
                .is_some_and(|parent| parent.local_name().as_str() == "html")
    }
    #[inline] fn may_have_presentational_hints(&self) -> bool {
        let Some(el) = self.element() else { return false; };
        el.ns.is_html() && el.flags & EL_HAS_PRES_HINTS != 0
    }
    fn synthesize_presentational_hints_for_legacy_attributes<'a, V>(
        &self,
        _visited_handling: VisitedHandlingMode,
        hints: &mut V,
    ) where
        V: Push<ApplicableDeclarationBlock<'a>>,
        Self: 'a,
    {
        if let Some(css) = self.hint_css() {
            push_hint_block(self.doc(), &css, hints);
        }
    }
    #[inline] fn local_name(&self) -> &M5LocalName {
        &self.element().expect("local_name on non-element").local_name
    }
    #[inline] fn namespace(&self) -> &M5Namespace {
        namespace_atom(self.element().expect("namespace on non-element").ns)
    }
    fn query_container_size(
        &self,
        _display: &style::values::specified::Display,
    ) -> euclid::default::Size2D<Option<app_units::Au>> {
        euclid::default::Size2D::new(None, None)
    }
    fn has_selector_flags(&self, _flags: ElementSelectorFlags) -> bool { false }
    fn relative_selector_search_direction(&self) -> ElementSelectorFlags { ElementSelectorFlags::empty() }
}

struct NoPainters;

impl RegisteredSpeculativePainters for NoPainters {
    fn get(&self, _name: &Atom) -> Option<&dyn RegisteredSpeculativePainter> {
        None
    }

    fn is_empty(&self) -> bool {
        true
    }
}

static NO_PAINTERS: NoPainters = NoPainters;

struct RecalcStyle<'a> {
    shared: SharedStyleContext<'a>,
}

impl<'a> DomTraversal<WaveNode<'a>> for RecalcStyle<'a> {
    fn process_preorder<F: FnMut(WaveNode<'a>)>(
        &self,
        context: &mut style::context::StyleContext<WaveNode<'a>>,
        node: WaveNode<'a>,
        note_child: F,
    ) {
        let Some(element) = node.as_element() else {
            return;
        };
        // SAFETY: the single-threaded traversal owns exclusive access to each node.
        let mut data = unsafe { element.ensure_data() };
        recalc_style_at(self, context, element, &mut data, note_child);
    }

    fn needs_postorder_traversal() -> bool {
        false
    }

    fn process_postorder(
        &self,
        _context: &mut style::context::StyleContext<WaveNode<'a>>,
        _node: WaveNode<'a>,
    ) {
        unreachable!("postorder traversal is disabled")
    }

    fn shared_context(&self) -> &SharedStyleContext<'_> {
        &self.shared
    }
}

fn document_element(doc: &Document) -> Option<NodeId> {
    let mut cur = doc.links(doc.root()).and_then(|links| links.first_child);
    while let Some(id) = cur {
        let links = doc.links(id)?;
        if links.kind == NodeKind::Element {
            return Some(id);
        }
        cur = links.next_sibling;
    }
    None
}

struct ThreadStateGuard;

impl ThreadStateGuard {
    fn enter_layout() -> Self {
        thread_state::enter(ThreadState::LAYOUT);
        Self
    }
}

impl Drop for ThreadStateGuard {
    fn drop(&mut self) {
        thread_state::exit(ThreadState::LAYOUT);
    }
}

fn prepare_inline_styles(doc: &mut Document) {
    if !doc.inline_styles_dirty {
        return;
    }
    let quirks = doc.quirks_mode();
    let url_data = doc.url_extra_data.clone();
    let lock = doc.shared_lock.clone();
    let elements = &mut doc.elements;
    let attr_pool = &doc.attr_pool;
    let strings = &doc.strings;
    let count = u32::try_from(elements.len()).unwrap_or(u32::MAX);
    for index in 0..count {
        let Some(el) = elements.get_mut(index) else {
            continue;
        };
        if el.flags & EL_HAS_STYLE_ATTR == 0 || el.inline_style().is_some() {
            continue;
        }
        let Some(css) = el
            .attrs(attr_pool)
            .iter()
            .find(|attr| attr.ns == NamespaceId::None && attr.local == local_name!("style"))
            .map(|attr| strings.get(attr.value))
        else {
            continue;
        };
        let block = parse_style_attribute(css, &url_data, None, quirks, CssRuleType::Style);
        el.set_inline_style(Some(ServoArc::new(lock.wrap(block))));
    }
    doc.inline_styles_dirty = false;
}

/// Resolve computed styles for the document element subtree and shadow roots.
pub fn resolve_styles(doc: &mut Document) {
    let _thread_guard = ThreadStateGuard::enter_layout();
    HINT_BLOCKS.with(|blocks| blocks.borrow_mut().clear());
    prepare_inline_styles(doc);
    let root_id = document_element(doc);
    let mut remaining = doc.take_damage();
    remaining.remove(Damage::STYLE);
    if let Some(root_id) = root_id {
        {
            let guard = doc.shared_lock.read();
            let guards = StylesheetGuards::same(&guard);
            doc.stylist.flush(&guards);
        }
        // All `&mut Document` mutations are complete; derive the shared pointer strictly
        // from `&*doc` for the immutable Stylo traversal so Stacked/Tree Borrows hold.
        let doc_ref: &Document = doc;
        let _doc_guard = DocGuard::set(doc_ref);
        let guard = doc_ref.shared_lock.read();
        let guards = StylesheetGuards::same(&guard);
        let root = handle(root_id);
        if let Some(mut data) = root.mutate_data() {
            data.hint.insert(RestyleHint::restyle_subtree());
        }
        let snapshots = SnapshotMap::new();
        let shared = SharedStyleContext {
            stylist: doc_ref.stylist.as_ref(),
            visited_styles_enabled: false,
            options: GLOBAL_STYLE_DATA.options.clone(),
            guards,
            current_time_for_animations: 0.0,
            traversal_flags: TraversalFlags::empty(),
            snapshot_map: &snapshots,
            animations: DocumentAnimationSet::default(),
            registered_speculative_painters: &NO_PAINTERS,
        };
        let recalc = RecalcStyle { shared };
        let token =
            <RecalcStyle<'_> as DomTraversal<WaveNode<'_>>>::pre_traverse(root, &recalc.shared);
        if token.should_traverse() {
            traverse_dom(&recalc, token, None);
        }
    }
    doc.mark_damage(remaining);
}

/// Return the resolved computed style for `node`.
#[inline]
pub fn computed_style(doc: &Document, node: NodeId) -> Option<ServoArc<ComputedValues>> {
    doc.element(node)?
        .stylo_data
        .borrow()
        .styles
        .get_primary()
        .cloned()
}

/// Inspect the resolved computed style for `node` without cloning its `Arc`.
#[inline]
pub fn with_computed_style<R>(
    doc: &Document,
    node: NodeId,
    f: impl FnOnce(&ComputedValues) -> R,
) -> Option<R> {
    let data = doc.element(node)?.stylo_data.borrow();
    let style = data.styles.get_primary()?;
    Some(f(style))
}

fn parse_selector_list(
    doc: &Document,
    selector: &str,
) -> Result<selectors::parser::SelectorList<SelectorImpl>, String> {
    SelectorParser::parse_author_origin_no_namespace(selector, &doc.url_extra_data)
        .map_err(|error| format!("{error:?}"))
}

fn run_query<'a, Q: SelectorQuery<WaveNode<'a>>>(
    doc: &'a Document,
    scope: NodeId,
    selector_str: &str,
    results: &mut Q::Output,
) -> Result<(), String> {
    let _doc_guard = DocGuard::set(doc);
    let selector_list = parse_selector_list(doc, selector_str)?;
    let root = handle(scope);
    stylo_query_selector::<WaveNode<'a>, Q>(root, &selector_list, results, MayUseInvalidation::No);
    Ok(())
}

/// Query the first element under `scope` matching `selector_str`.
pub fn query_selector(
    doc: &Document,
    scope: NodeId,
    selector_str: &str,
) -> Result<Option<NodeId>, String> {
    let mut results: Option<WaveNode<'_>> = None;
    run_query::<QueryFirst>(doc, scope, selector_str, &mut results)?;
    Ok(results.map(|node| node.node_id()))
}

/// Query every element under `scope` matching `selector_str`, in tree order.
pub fn query_selector_all(
    doc: &Document,
    scope: NodeId,
    selector_str: &str,
) -> Result<Vec<NodeId>, String> {
    let mut results: QuerySelectorAllResult<WaveNode<'_>> = Default::default();
    run_query::<QueryAll>(doc, scope, selector_str, &mut results)?;
    Ok(results.into_iter().map(|node| node.node_id()).collect())
}

/// Whether `node` matches `selector_str`.
pub fn matches_selector(doc: &Document, node: NodeId, selector_str: &str) -> Result<bool, String> {
    let _doc_guard = DocGuard::set(doc);
    let selector_list = parse_selector_list(doc, selector_str)?;
    let node = handle(node);
    if node.as_element().is_none() {
        return Ok(false);
    }
    Ok(element_matches(&node, &selector_list, doc.quirks_mode()))
}

#[cfg(test)]
mod tests {
    use super::{computed_style, matches_selector, query_selector, query_selector_all, resolve_styles};
    use crate::element::NamespaceId;
    use crate::{Document, NodeId};
    use markup5ever::LocalName;
    use style::color::AbsoluteColor;

    fn create(doc: &mut Document, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let id = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
        for (name, value) in attrs {
            doc.set_attr(id, LocalName::from(*name), NamespaceId::None, None, value);
        }
        id
    }

    #[test]
    fn id_selectors_isolate_style_sharing_and_honor_quirks() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        let hit = create(&mut doc, "div", &[("id", "hit")]);
        let miss = create(&mut doc, "div", &[("id", "miss")]);
        let plain = create(&mut doc, "div", &[]);
        doc.append_child(doc.root(), body);
        doc.append_child(body, hit);
        doc.append_child(body, miss);
        doc.append_child(body, plain);
        doc.add_author_stylesheet("div { color: blue; } #hit { color: red; }");
        resolve_styles(&mut doc);
        let color = |node| *computed_style(&doc, node).expect("style").get_color();
        assert_eq!(color(hit), AbsoluteColor::srgb_legacy(255, 0, 0, 1.0));
        assert_eq!(color(miss), AbsoluteColor::srgb_legacy(0, 0, 255, 1.0));
        assert_eq!(color(plain), AbsoluteColor::srgb_legacy(0, 0, 255, 1.0));
        let root = doc.root();
        assert_eq!(query_selector(&doc, root, "#hit"), Ok(Some(hit)));
        assert_eq!(query_selector(&doc, root, "#miss"), Ok(Some(miss)));
        assert_eq!(matches_selector(&doc, hit, "#hit"), Ok(true));
        assert_eq!(matches_selector(&doc, miss, "#hit"), Ok(false));

        let mut quirks = Document::new();
        quirks.set_quirks_mode(style::context::QuirksMode::Quirks);
        let el = create(&mut quirks, "div", &[("id", "FOO")]);
        quirks.append_child(quirks.root(), el);
        quirks.add_author_stylesheet("#foo { color: green; }");
        resolve_styles(&mut quirks);
        let quirks_color = *computed_style(&quirks, el).expect("style").get_color();
        assert_eq!(quirks_color, AbsoluteColor::srgb_legacy(0, 128, 0, 1.0));
        let root = quirks.root();
        assert_eq!(query_selector(&quirks, root, "#foo"), Ok(Some(el)));
    }

    #[test]
    fn cascade_specificity_prefers_id_over_tag() {
        let mut doc = Document::new();
        let div = create(&mut doc, "div", &[("id", "hero")]);
        doc.append_child(doc.root(), div);
        doc.add_author_stylesheet("div { color: blue; } #hero { color: red; }");
        resolve_styles(&mut doc);
        let style = computed_style(&doc, div).expect("computed style");
        assert_eq!(
            *style.get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );
    }

    #[test]
    fn font_size_inherits_from_parent() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        let span = create(&mut doc, "span", &[]);
        doc.append_child(doc.root(), body);
        doc.append_child(body, span);
        doc.add_author_stylesheet("body { font-size: 20px; }");
        resolve_styles(&mut doc);
        let size = computed_style(&doc, span)
            .expect("style")
            .get_font()
            .font_size
            .computed_size()
            .px();
        assert!((size - 20.0).abs() < 0.01, "unexpected size {size}");
    }

    #[test]
    fn inline_style_overrides_author_sheet() {
        let mut doc = Document::new();
        let div = create(&mut doc, "div", &[("style", "color: green")]);
        doc.append_child(doc.root(), div);
        doc.add_author_stylesheet("div { color: blue; }");
        resolve_styles(&mut doc);
        let style = computed_style(&doc, div).expect("computed style");
        assert_eq!(
            *style.get_color(),
            AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
        );
    }

    #[test]
    fn selector_queries_match_classes_ids_attrs_and_combinators() {
        let mut doc = Document::new();
        let app = create(&mut doc, "div", &[("id", "app"), ("class", "container")]);
        let first = create(
            &mut doc,
            "div",
            &[("class", "item active"), ("data-role", "hero")],
        );
        let second = create(&mut doc, "div", &[("class", "item")]);
        let span = create(&mut doc, "span", &[("class", "item")]);
        doc.append_child(doc.root(), app);
        doc.append_child(app, first);
        doc.append_child(app, second);
        doc.append_child(first, span);
        let root = doc.root();
        let q = |sel: &str| query_selector(&doc, root, sel);
        let qa = |sel: &str| query_selector_all(&doc, root, sel);
        let m = |node, sel: &str| matches_selector(&doc, node, sel);
        assert_eq!(q(".item"), Ok(Some(first)));
        assert_eq!(qa(".item"), Ok(vec![first, span, second]));
        assert_eq!(query_selector(&doc, app, "span"), Ok(Some(span)));
        assert_eq!(query_selector(&doc, first, "div"), Ok(None));
        assert_eq!(q("#app"), Ok(Some(app)));
        assert_eq!(q("div[data-role=\"hero\"]"), Ok(Some(first)));
        assert_eq!(q("#app > .item"), Ok(Some(first)));
        assert_eq!(q(".container .item"), Ok(Some(first)));
        assert_eq!(q("#app > .item:nth-child(2)"), Ok(Some(second)));
        assert_eq!(qa("#app > .item"), Ok(vec![first, second]));
        assert_eq!(m(first, ".item.active"), Ok(true));
        assert_eq!(m(second, ".item.active"), Ok(false));
        assert_eq!(m(span, "div > span"), Ok(true));
        assert_eq!(m(first, "div > span"), Ok(false));
        assert_eq!(m(first, ":first-child"), Ok(true));
        assert_eq!(m(second, ":first-child"), Ok(false));
        assert_eq!(m(first, "div[data-role=hero]"), Ok(true));
        assert_eq!(m(first, "#app > .item"), Ok(true));
        assert_eq!(m(app, "#app > .item"), Ok(false));
    }
}
