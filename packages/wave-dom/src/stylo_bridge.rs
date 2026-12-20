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
        raw: id.raw() as usize,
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

fn local_name_matches(doc: &Document, el: &ElementData, expected: &M5LocalName) -> bool {
    let stored: &str = &el.local_name;
    let expected: &str = expected;
    if doc.is_xml()
        || !matches!(
            el.ns,
            NamespaceId::Html | NamespaceId::Svg | NamespaceId::MathMl
        )
    {
        stored == expected
    } else {
        stored.eq_ignore_ascii_case(expected)
    }
}

fn attr_local_matches(
    doc: &Document,
    el: &ElementData,
    stored: &M5LocalName,
    expected: &M5LocalName,
) -> bool {
    let stored: &str = stored;
    let expected: &str = expected;
    if doc.is_xml()
        || !matches!(
            el.ns,
            NamespaceId::Html | NamespaceId::Svg | NamespaceId::MathMl
        )
    {
        stored == expected
    } else {
        stored.eq_ignore_ascii_case(expected)
    }
}

fn lang_tag_matches(lang: &str, arg: &str) -> bool {
    let arg = arg.trim();
    if arg.is_empty() {
        return false;
    }
    let lang = lang.trim();
    if arg == "*" {
        return !lang.is_empty();
    }
    let (l, a) = (lang.as_bytes(), arg.as_bytes());
    l.eq_ignore_ascii_case(a)
        || (l.len() > a.len() && l[a.len()] == b'-' && l[..a.len()].eq_ignore_ascii_case(a))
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
        NodeId::from_raw(self.raw as u32).expect("WaveNode raw id must be non-zero")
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
            cur = crate::flat_tree::flat_parent(doc, id);
        }
        None
    }

    fn matches_lang(&self, arg: &str) -> bool {
        self.element_lang()
            .is_some_and(|lang| lang_tag_matches(lang, arg))
    }

    fn nearest_dir(&self) -> Option<&'a str> {
        let doc = self.doc();
        let mut cur = Some(self.node_id());
        while let Some(id) = cur {
            let is_html = doc.element(id).is_some_and(|el| el.ns.is_html());
            let value = is_html.then(|| doc.attr(id, &local_name!("dir"))).flatten();
            if let Some(value) = value {
                let value = value.trim();
                if value.eq_ignore_ascii_case("ltr") {
                    return Some("ltr");
                }
                if value.eq_ignore_ascii_case("rtl") {
                    return Some("rtl");
                }
            }
            cur = crate::flat_tree::flat_parent(doc, id);
        }
        None
    }

    fn matches_dir(&self, dir: &str) -> bool {
        let target = dir.trim();
        if !(target.eq_ignore_ascii_case("ltr") || target.eq_ignore_ascii_case("rtl")) {
            return false;
        }
        self.nearest_dir()
            .unwrap_or("ltr")
            .eq_ignore_ascii_case(target)
    }

    fn hint_css(&self) -> Option<String> {
        let el = self.element()?;
        if !el.ns.is_html() {
            return None;
        }
        let doc = self.doc();
        let node = self.node_id();
        let name: &str = &el.local_name;
        let mut css = String::new();
        if matches!(
            name,
            "img"
                | "iframe"
                | "table"
                | "td"
                | "th"
                | "hr"
                | "embed"
                | "object"
                | "video"
                | "canvas"
                | "input"
                | "marquee"
                | "col"
                | "colgroup"
        ) {
            for (attr, prop) in [("width", "width"), ("height", "height")] {
                if let Some(value) = doc.attr(node, &M5LocalName::from(attr)) {
                    if let Some(valid) = validate_html_dimension(value) {
                        css.push_str(prop);
                        css.push(':');
                        css.push_str(&valid);
                        css.push(';');
                    }
                }
            }
        }
        if matches!(
            name,
            "body" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "marquee"
        ) {
            if let Some(value) = doc.attr(node, &local_name!("bgcolor")) {
                if let Some(color) = validate_html_color(value) {
                    css.push_str("background-color:");
                    css.push_str(&color);
                    css.push(';');
                }
            }
        }
        if matches!(
            name,
            "p" | "div"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "table"
                | "tr"
                | "td"
                | "th"
                | "thead"
                | "tbody"
                | "tfoot"
                | "col"
                | "colgroup"
                | "caption"
                | "hr"
        ) {
            if let Some(value) = doc.attr(node, &local_name!("align")) {
                let lower = value.trim().to_ascii_lowercase();
                if matches!(lower.as_str(), "left" | "right" | "center" | "justify") {
                    css.push_str("text-align:");
                    css.push_str(&lower);
                    css.push(';');
                }
            }
        }
        if matches!(
            name,
            "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" | "col" | "colgroup"
        ) {
            if let Some(value) = doc.attr(node, &local_name!("valign")) {
                let lower = value.trim().to_ascii_lowercase();
                if matches!(lower.as_str(), "top" | "middle" | "bottom" | "baseline") {
                    css.push_str("vertical-align:");
                    css.push_str(&lower);
                    css.push(';');
                }
            }
        }
        if let Some(value) = doc.attr(node, &local_name!("dir")) {
            let lower = value.trim().to_ascii_lowercase();
            if lower == "ltr" {
                css.push_str("direction:ltr;");
            } else if lower == "rtl" {
                css.push_str("direction:rtl;");
            }
        }
        if name == "table" {
            if let Some(value) = doc.attr(node, &local_name!("border")) {
                if let Some(width) = parse_positive_border(value) {
                    css.push_str("border-width:");
                    css.push_str(&width.to_string());
                    css.push_str("px;");
                }
            }
        }
        if matches!(name, "td" | "th") && doc.attr(node, &local_name!("nowrap")).is_some() {
            css.push_str("white-space:nowrap;");
        }
        if name == "font" {
            if let Some(value) = doc.attr(node, &local_name!("color")) {
                if let Some(color) = validate_html_color(value) {
                    css.push_str("color:");
                    css.push_str(&color);
                    css.push(';');
                }
            }
        }
        (!css.is_empty()).then_some(css)
    }
}

fn validate_html_dimension(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty()
        || value
            .bytes()
            .any(|byte| matches!(byte, b';' | b'{' | b'}' | b':'))
    {
        return None;
    }
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == 0 {
        return None;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        let mut end = index + 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end > index + 1 {
            index = end;
        }
    }
    let number = &value[..index];
    let percent = bytes.get(index) == Some(&b'%');
    let mut out = String::with_capacity(number.len() + 3);
    out.push_str(number);
    out.push_str(if percent { "%" } else { "px" });
    Some(out)
}

fn validate_html_color(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty()
        || value
            .bytes()
            .any(|byte| matches!(byte, b';' | b'{' | b'}' | b':' | b'<' | b'>'))
    {
        return None;
    }
    let bytes = value.as_bytes();
    if bytes[0] == b'#' {
        let hex = &bytes[1..];
        let valid_len = matches!(hex.len(), 3 | 4 | 6 | 8);
        return (valid_len && hex.iter().all(u8::is_ascii_hexdigit)).then(|| value.to_owned());
    }
    if bytes.iter().all(u8::is_ascii_alphabetic) {
        return Some(value.to_owned());
    }
    let lower = value.to_ascii_lowercase();
    let functional = lower.starts_with("rgb(") || lower.starts_with("rgba(");
    if !functional || !lower.ends_with(')') {
        return None;
    }
    let safe = bytes.iter().all(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'(' | b')' | b',' | b'.' | b'%' | b' ' | b'/' | b'+' | b'-'
            )
    });
    safe.then(|| value.to_owned())
}

fn parse_positive_border(raw: &str) -> Option<u32> {
    let value = raw.trim();
    if value
        .bytes()
        .any(|byte| matches!(byte, b';' | b'{' | b'}' | b':'))
    {
        return None;
    }
    let digits: String = value.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok().filter(|width| *width > 0)
}

fn namespace_atom(ns: NamespaceId) -> &'static M5Namespace {
    match ns {
        NamespaceId::Html => &NS_ALL[0],
        NamespaceId::Svg => &NS_ALL[1],
        NamespaceId::MathMl => &NS_ALL[2],
        NamespaceId::XLink => &NS_ALL[3],
        NamespaceId::Xml => &NS_ALL[4],
        NamespaceId::Xmlns => &NS_ALL[5],
        NamespaceId::None | NamespaceId::Custom => &NS_ALL[6],
    }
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
    fn style_data<'b>(&self) -> Option<&'b style::stylist::CascadeData> where Self: 'b {
        Some(self.doc().shadow_root_data(self.node_id())?.cascade_data.as_ref())
    }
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
        self.element().is_some_and(|el| local_name_matches(self.doc(), el, local_name))
    }
    #[inline] fn has_namespace(&self, ns: &M5Namespace) -> bool {
        let Some(el) = self.element() else { return false; };
        if el.ns == NamespaceId::Custom {
            return el.custom_namespace() == Some(ns);
        }
        namespace_atom(el.ns) == ns
    }
    fn is_same_type(&self, other: &Self) -> bool {
        let (Some(a), Some(b)) = (self.element(), other.element()) else { return false; };
        if a.ns != b.ns { return false; }
        if self.doc().is_xml() || !matches!(a.ns, NamespaceId::Html | NamespaceId::Svg | NamespaceId::MathMl) {
            return a.local_name == b.local_name;
        }
        let name_a: &str = &a.local_name;
        let name_b: &str = &b.local_name;
        name_a.eq_ignore_ascii_case(name_b)
    }
    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&style::Namespace>,
        local_name: &style::LocalName,
        operation: &AttrSelectorOperation<&AtomString>,
    ) -> bool {
        let Some(el) = self.element() else { return false; };
        let doc = self.doc();
        el.attrs(&doc.attr_pool).iter().enumerate().any(|(index, attr)| {
            if !attr_local_matches(doc, el, &attr.local, &local_name.0) { return false; }
            let slot = el.attr_start + index as u32;
            let ns_matches = match ns {
                NamespaceConstraint::Any => true,
                NamespaceConstraint::Specific(expected) => {
                    if attr.ns == NamespaceId::Custom {
                        doc.attr_pool.custom_attr_ns(slot) == Some(&expected.0)
                    } else {
                        attr.ns.to_markup5ever() == expected.0
                    }
                }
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
            NonTSPseudoClass::Lang(lang) => self.matches_lang(lang),
            NonTSPseudoClass::Dir(dir) => self.matches_dir(dir),
            _ => {
                let flag = pseudo_class.state_flag();
                !flag.is_empty() && state.intersects(flag)
            }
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
    fn imported_part(&self, name: &AtomIdent) -> Option<AtomIdent> {
        let el = self.element()?;
        if el.flags & EL_HAS_EXPORTPARTS == 0 { return None; }
        let doc = self.doc();
        let expected: &str = &name.0;
        let attr = doc.attr(self.node_id(), &local_name!("exportparts"))?;
        for token in attr.split_ascii_whitespace() {
            let mut parts = token.split(':');
            let Some(inner) = parts.next() else { continue; };
            let outer = parts.next().unwrap_or(inner);
            if outer == expected { return Some(AtomIdent::from(inner)); }
        }
        None
    }
    fn is_part(&self, name: &AtomIdent) -> bool {
        let Some(el) = self.element() else { return false; };
        if el.flags & EL_HAS_PART == 0 { return false; }
        let doc = self.doc();
        let expected: &str = &name.0;
        doc.attr(self.node_id(), &local_name!("part"))
            .is_some_and(|value| value.split_ascii_whitespace().any(|part| part == expected))
    }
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
        self.parent_node().is_some_and(|parent| parent.node_id() == self.doc().root())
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
    fn each_part<F>(&self, mut callback: F) where F: FnMut(&AtomIdent) {
        let Some(el) = self.element() else { return; };
        if el.flags & EL_HAS_PART == 0 { return; }
        let doc = self.doc();
        if let Some(attr) = doc.attr(self.node_id(), &local_name!("part")) {
            for token in attr.split_ascii_whitespace() {
                let part = AtomIdent::from(token);
                callback(&part);
            }
        }
    }
    fn each_exported_part<F>(&self, name: &AtomIdent, mut callback: F) where F: FnMut(&AtomIdent) {
        let Some(el) = self.element() else { return; };
        if el.flags & EL_HAS_EXPORTPARTS == 0 { return; }
        let doc = self.doc();
        let expected: &str = &name.0;
        let Some(attr) = doc.attr(self.node_id(), &local_name!("exportparts")) else { return; };
        for token in attr.split_ascii_whitespace() {
            let mut parts = token.split(':');
            let Some(inner) = parts.next() else { continue; };
            let outer = parts.next().unwrap_or(inner);
            if inner == expected {
                let exported = AtomIdent::from(outer);
                callback(&exported);
            }
        }
    }
    fn each_custom_state<F>(&self, _callback: F) where F: FnMut(&AtomIdent) {}
    fn each_attr_name<F>(&self, mut callback: F) where F: FnMut(&style::LocalName) {
        if let Some(el) = self.element() {
            for attr in el.attrs(&self.doc().attr_pool) { callback(style::LocalName::cast(&attr.local)); }
        }
    }
    fn has_dirty_descendants(&self) -> bool {
        self.links().is_some_and(|links| {
            links.flags & crate::NODE_STYLE_DESCENDANT_DIRTY != 0
        })
    }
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
            .enumerate()
            .find(|(index, entry)| {
                if !attr_local_matches(doc, el, &entry.local, &attr.0) {
                    return false;
                }
                if ns == NamespaceId::Custom {
                    let slot = el.attr_start + *index as u32;
                    doc.attr_pool.custom_attr_ns(slot) == Some(&namespace.0)
                } else {
                    entry.ns == ns
                }
            })
            .map(|(_, entry)| doc.strings.get(entry.value).to_owned())
    }
    fn lang_attr(&self) -> Option<AtomString> {
        self.element_lang().map(AtomString::from)
    }
    fn match_element_lang(
        &self,
        override_lang: Option<Option<style::selector_parser::AttrValue>>,
        value: &style::selector_parser::Lang,
    ) -> bool {
        if let Some(override_lang) = override_lang {
            let lang = override_lang.as_ref().map_or("", |v| v.as_ref());
            return lang_tag_matches(lang, value);
        }
        self.matches_lang(value)
    }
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
        let el = self.element().expect("namespace on non-element");
        if el.ns == NamespaceId::Custom {
            if let Some(ns) = el.custom_namespace() {
                return ns;
            }
        }
        namespace_atom(el.ns)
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
        data.clear_restyle_flags_and_damage();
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
    let damage = doc.take_damage();
    let had_style_damage = damage.contains(Damage::STYLE);
    let mut remaining = damage;
    remaining.remove(Damage::STYLE);
    let full_restyle = doc.full_restyle_needed;
    let mut dirty_elements = Vec::new();
    if full_restyle {
        doc.clear_style_dirty();
    } else if had_style_damage {
        dirty_elements = doc.collect_style_dirty_elements();
        for &id in &dirty_elements {
            if let Some(el) = doc.element(id) {
                el.stylo_data
                    .borrow_mut()
                    .hint
                    .insert(RestyleHint::RESTYLE_SELF);
            }
        }
    }
    let should_traverse = root_id.is_some() && (full_restyle || !dirty_elements.is_empty());
    if should_traverse {
        let root_id = root_id.expect("root id checked above");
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
        if full_restyle {
            if let Some(mut data) = root.mutate_data() {
                data.hint.insert(RestyleHint::restyle_subtree());
            }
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
    doc.clear_style_dirty();
    doc.full_restyle_needed = false;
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
    use crate::element::{NamespaceId, ShadowRootMode};
    use crate::{Document, NodeId, NodeKind};
    use markup5ever::LocalName;
    use style::color::AbsoluteColor;
    use style::values::computed::length_percentage::Unpacked;
    use style::values::computed::{BoxSizing, DirectionProperty, Display, Size, TextAlign};
    use stylo_dom::ElementState;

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

    #[test]
    fn shadow_stylesheet_applies_host_inner_part_and_slotted_rules() {
        let mut doc = Document::new();
        let host = create(&mut doc, "div", &[]);
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let span = create(&mut doc, "span", &[("id", "s")]);
        doc.append_child(shadow, span);
        let part = create(&mut doc, "em", &[("part", "label")]);
        doc.append_child(shadow, part);
        let slot = create(&mut doc, "slot", &[]);
        doc.append_child(shadow, slot);
        let slotted = create(&mut doc, "strong", &[]);
        doc.append_child(host, slotted);
        doc.add_shadow_stylesheet(
            shadow,
            ":host { color: rgb(0, 0, 255); }\
             span { display: block; }\
             ::part(label) { color: rgb(0, 128, 0); }\
             ::slotted(strong) { display: block; }",
        );
        doc.resolve_styles();
        assert_eq!(
            *computed_style(&doc, host).expect("host style").get_color(),
            AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
        );
        assert_eq!(
            computed_style(&doc, span)
                .expect("span style")
                .get_box()
                .display,
            Display::Block
        );
        assert_eq!(
            *computed_style(&doc, part).expect("part style").get_color(),
            AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
        );
        assert_eq!(
            computed_style(&doc, slotted)
                .expect("slotted style")
                .get_box()
                .display,
            Display::Block
        );

        doc.add_author_stylesheet("span { color: red; }");
        doc.resolve_styles();
        assert_ne!(
            *computed_style(&doc, span).expect("span style").get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );
    }

    #[test]
    fn shadow_style_element_registers_on_shadow_root() {
        let mut doc = Document::new();
        let host = create(&mut doc, "div", &[]);
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let style = create(&mut doc, "style", &[]);
        let css = doc.create_text("span { display: block; }");
        doc.append_child(style, css);
        doc.append_child(shadow, style);
        doc.update_style_element(style);
        let span = create(&mut doc, "span", &[]);
        doc.append_child(shadow, span);
        doc.resolve_styles();
        assert_eq!(doc.author_stylesheets().count(), 0);
        assert_eq!(
            computed_style(&doc, span)
                .expect("span style")
                .get_box()
                .display,
            Display::Block
        );
    }

    #[test]
    fn ua_stylesheet_matches_chrome_defaults() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        doc.append_child(doc.root(), body);
        let dialog = create(&mut doc, "dialog", &[]);
        let open_dialog = create(&mut doc, "dialog", &[("open", "")]);
        let hidden_input = create(&mut doc, "input", &[("type", "hidden")]);
        let text_input = create(&mut doc, "input", &[]);
        let slot = create(&mut doc, "slot", &[]);
        let anchor = create(&mut doc, "a", &[("href", "/x")]);
        let img = create(&mut doc, "img", &[]);
        let summary = create(&mut doc, "summary", &[]);
        let until_found = create(&mut doc, "div", &[("hidden", "until-found")]);
        let hidden = create(&mut doc, "div", &[("hidden", "")]);
        let button = create(&mut doc, "button", &[]);
        let textarea = create(&mut doc, "textarea", &[]);
        let mark = create(&mut doc, "mark", &[]);
        let details = create(&mut doc, "details", &[]);
        let details_child = create(&mut doc, "span", &[]);
        doc.append_child(details, details_child);
        let open_details = create(&mut doc, "details", &[("open", "")]);
        let open_child = create(&mut doc, "span", &[]);
        doc.append_child(open_details, open_child);
        let children = [
            dialog,
            open_dialog,
            hidden_input,
            text_input,
            slot,
            anchor,
            img,
            summary,
            until_found,
            hidden,
            button,
            textarea,
            mark,
            details,
            open_details,
        ];
        for child in children {
            doc.append_child(body, child);
        }
        doc.resolve_styles();
        let display = |node| computed_style(&doc, node).expect("style").get_box().display;
        assert_eq!(display(dialog), Display::None);
        assert_eq!(display(open_dialog), Display::Block);
        assert_eq!(display(hidden_input), Display::None);
        assert_eq!(display(text_input), Display::InlineBlock);
        assert_eq!(display(slot), Display::Contents);
        assert_eq!(display(img), Display::Inline);
        assert!(display(summary).is_list_item());
        assert_eq!(display(until_found), Display::Block);
        assert_eq!(display(hidden), Display::None);
        assert_eq!(display(details_child), Display::None);
        assert_ne!(display(open_child), Display::None);
        assert_eq!(
            *computed_style(&doc, anchor)
                .expect("anchor style")
                .get_color(),
            AbsoluteColor::srgb_legacy(0, 0, 238, 1.0)
        );
        assert_eq!(
            *computed_style(&doc, mark).expect("mark style").get_color(),
            AbsoluteColor::srgb_legacy(0, 0, 0, 1.0)
        );
        assert_eq!(
            *computed_style(&doc, button)
                .expect("button style")
                .get_box_sizing(),
            BoxSizing::BorderBox
        );
        assert_eq!(
            *computed_style(&doc, text_input)
                .expect("input style")
                .get_box_sizing(),
            BoxSizing::ContentBox
        );
        assert_eq!(
            *computed_style(&doc, textarea)
                .expect("textarea style")
                .get_box_sizing(),
            BoxSizing::ContentBox
        );
    }

    #[test]
    fn pseudo_classes_match_static_and_dynamic_states() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        doc.append_child(doc.root(), body);
        let link = create(&mut doc, "a", &[("href", "/x")]);
        let required = create(
            &mut doc,
            "input",
            &[("required", ""), ("placeholder", "type here")],
        );
        let optional = create(&mut doc, "input", &[]);
        let disabled = create(&mut doc, "button", &[("disabled", "")]);
        let enabled = create(&mut doc, "button", &[]);
        let editable = create(&mut doc, "div", &[("contenteditable", "true")]);
        let readonly_div = create(&mut doc, "div", &[]);
        let custom = create(&mut doc, "x-widget", &[]);
        let checked = create(&mut doc, "input", &[("type", "checkbox"), ("checked", "")]);
        let open_details = create(&mut doc, "details", &[("open", "")]);
        for node in [
            link,
            required,
            optional,
            disabled,
            enabled,
            editable,
            readonly_div,
            custom,
            checked,
            open_details,
        ] {
            doc.append_child(body, node);
        }
        let m = |doc: &Document, node, sel| matches_selector(doc, node, sel);
        assert_eq!(m(&doc, link, ":link"), Ok(true));
        assert_eq!(m(&doc, link, ":any-link"), Ok(true));
        assert_eq!(m(&doc, required, ":required"), Ok(true));
        assert_eq!(m(&doc, required, ":optional"), Ok(false));
        assert_eq!(m(&doc, required, ":invalid"), Ok(true));
        assert_eq!(m(&doc, required, ":placeholder-shown"), Ok(true));
        assert_eq!(m(&doc, required, ":read-write"), Ok(true));
        assert_eq!(m(&doc, readonly_div, ":read-only"), Ok(true));
        assert_eq!(m(&doc, readonly_div, ":read-write"), Ok(false));
        assert_eq!(m(&doc, editable, ":read-write"), Ok(true));
        assert_eq!(m(&doc, disabled, ":disabled"), Ok(true));
        assert_eq!(m(&doc, disabled, ":enabled"), Ok(false));
        assert_eq!(m(&doc, enabled, ":enabled"), Ok(true));
        assert_eq!(m(&doc, enabled, ":disabled"), Ok(false));
        assert_eq!(m(&doc, custom, ":defined"), Ok(false));
        assert_eq!(m(&doc, body, ":defined"), Ok(true));
        assert_eq!(m(&doc, optional, ":required"), Ok(false));
        assert_eq!(m(&doc, optional, ":valid"), Ok(true));
        assert_eq!(m(&doc, optional, ":placeholder-shown"), Ok(false));
        assert_eq!(m(&doc, checked, ":checked"), Ok(true));
        assert_eq!(m(&doc, open_details, ":open"), Ok(true));

        let dynamic = [
            (":hover", ElementState::HOVER),
            (":active", ElementState::ACTIVE),
            (":focus", ElementState::FOCUS),
            (":focus-within", ElementState::FOCUS_WITHIN),
            (":focus-visible", ElementState::FOCUSRING),
            (":target", ElementState::URLTARGET),
            (":indeterminate", ElementState::INDETERMINATE),
            (":in-range", ElementState::INRANGE),
            (":out-of-range", ElementState::OUTOFRANGE),
            (":fullscreen", ElementState::FULLSCREEN),
            (":modal", ElementState::MODAL),
            (":popover-open", ElementState::POPOVER_OPEN),
            (":user-valid", ElementState::USER_VALID),
            (":user-invalid", ElementState::USER_INVALID),
            (":default", ElementState::DEFAULT),
        ];
        for (selector, state) in dynamic {
            assert_eq!(
                m(&doc, readonly_div, selector),
                Ok(false),
                "{selector} initially off"
            );
            assert!(doc.set_element_state(readonly_div, state, true));
            assert_eq!(
                m(&doc, readonly_div, selector),
                Ok(true),
                "{selector} enabled"
            );
            assert!(doc.set_element_state(readonly_div, state, false));
            assert_eq!(
                m(&doc, readonly_div, selector),
                Ok(false),
                "{selector} disabled"
            );
        }
        assert_eq!(m(&doc, link, ":visited"), Ok(false));
        assert!(doc.set_element_state(link, ElementState::VISITED, true));
        assert_eq!(m(&doc, link, ":visited"), Ok(true));
        assert_eq!(m(&doc, link, ":any-link"), Ok(true));
        assert!(doc.set_element_state(link, ElementState::VISITED, false));
        assert_eq!(m(&doc, link, ":visited"), Ok(false));
    }

    #[test]
    fn dir_and_lang_pseudo_classes_cross_shadow_boundaries() {
        let mut doc = Document::new();
        let host = create(&mut doc, "div", &[("dir", "rtl"), ("lang", "en-US")]);
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let inner = create(&mut doc, "span", &[]);
        doc.append_child(shadow, inner);
        let ltr = create(&mut doc, "span", &[("dir", "ltr")]);
        doc.append_child(shadow, ltr);
        let plain = create(&mut doc, "span", &[]);
        doc.append_child(doc.root(), plain);
        assert_eq!(matches_selector(&doc, inner, ":dir(rtl)"), Ok(true));
        assert_eq!(matches_selector(&doc, inner, ":dir(ltr)"), Ok(false));
        assert_eq!(matches_selector(&doc, inner, ":lang(en)"), Ok(true));
        assert_eq!(matches_selector(&doc, inner, ":lang(english)"), Ok(false));
        assert_eq!(matches_selector(&doc, ltr, ":dir(ltr)"), Ok(true));
        assert_eq!(matches_selector(&doc, ltr, ":dir(rtl)"), Ok(false));
        assert_eq!(matches_selector(&doc, plain, ":dir(ltr)"), Ok(true));
    }

    #[test]
    fn presentational_hints_are_safe_and_element_scoped() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        doc.append_child(doc.root(), body);
        let wide_div = create(&mut doc, "div", &[("width", "100")]);
        let injected = create(&mut doc, "table", &[("bgcolor", "red;display:none")]);
        let rtl_div = create(&mut doc, "div", &[("dir", "rtl")]);
        let justify_div = create(&mut doc, "div", &[("align", "justify")]);
        let img = create(&mut doc, "img", &[("width", "120"), ("height", "50%")]);
        for node in [wide_div, injected, rtl_div, justify_div, img] {
            doc.append_child(body, node);
        }
        doc.resolve_styles();
        assert!(matches!(
            computed_style(&doc, wide_div)
                .expect("div style")
                .get_position()
                .width,
            Size::Auto
        ));
        assert_eq!(
            computed_style(&doc, injected)
                .expect("table style")
                .get_box()
                .display,
            Display::Table
        );
        assert_eq!(
            *computed_style(&doc, rtl_div)
                .expect("rtl style")
                .get_inherited_box()
                .get_direction(),
            DirectionProperty::Rtl
        );
        assert_eq!(
            *computed_style(&doc, justify_div)
                .expect("align style")
                .get_text_align(),
            TextAlign::Justify
        );
        let img_style = computed_style(&doc, img).expect("img style");
        let pos = img_style.get_position();
        match pos.width {
            Size::LengthPercentage(ref lp) => match lp.0.unpack() {
                Unpacked::Length(length) => assert!((length.px() - 120.0).abs() < 0.01),
                other => panic!("unexpected width {other:?}"),
            },
            ref other => panic!("unexpected width {other:?}"),
        }
        match pos.height {
            Size::LengthPercentage(ref lp) => match lp.0.unpack() {
                Unpacked::Percentage(percentage) => {
                    assert!((percentage.0 - 0.5).abs() < 0.01)
                }
                other => panic!("unexpected height {other:?}"),
            },
            ref other => panic!("unexpected height {other:?}"),
        }
    }

    #[test]
    fn linked_stylesheet_lifecycle_and_font_face_collection() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        doc.append_child(doc.root(), body);
        let p = create(&mut doc, "p", &[]);
        doc.append_child(body, p);
        let link = create(&mut doc, "link", &[]);
        doc.append_child(doc.root(), link);
        doc.add_linked_stylesheet(
            link,
            "@font-face { font-family: X; src: url(x.woff2); } p { color: red; }",
            Some("screen"),
        );
        assert_eq!(doc.collect_font_face_rules().len(), 1);
        assert_eq!(doc.author_stylesheet_media(0), Some("screen"));
        doc.resolve_styles();
        assert_eq!(
            *computed_style(&doc, p).expect("p style").get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );
        assert!(doc.remove_stylesheet_for_node(link));
        doc.resolve_styles();
        assert_ne!(
            *computed_style(&doc, p).expect("p style").get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );
        assert!(doc.collect_font_face_rules().is_empty());
    }

    #[test]
    fn svg_and_mathml_names_match_case_insensitively_in_html_documents() {
        let mut doc = Document::new();
        let svg = doc.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
        let grad = doc.create_element(LocalName::from("linearGradient"), NamespaceId::Svg, None);
        doc.set_attr(
            grad,
            LocalName::from("viewBox"),
            NamespaceId::None,
            None,
            "0 0 10 10",
        );
        doc.append_child(doc.root(), svg);
        doc.append_child(svg, grad);
        assert_eq!(matches_selector(&doc, grad, "lineargradient"), Ok(true));
        assert_eq!(matches_selector(&doc, grad, "linearGradient"), Ok(true));
        assert_eq!(
            matches_selector(&doc, grad, "[viewbox=\"0 0 10 10\"]"),
            Ok(true)
        );
        assert_eq!(matches_selector(&doc, grad, "[VIEWBOX]"), Ok(true));

        let mut xml = Document::new();
        xml.set_xml(true);
        let xsvg = xml.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
        let xgrad = xml.create_element(LocalName::from("linearGradient"), NamespaceId::Svg, None);
        xml.append_child(xml.root(), xsvg);
        xml.append_child(xsvg, xgrad);
        assert_eq!(matches_selector(&xml, xgrad, "lineargradient"), Ok(false));
        assert_eq!(matches_selector(&xml, xgrad, "linearGradient"), Ok(true));
    }

    #[test]
    fn incremental_leaf_class_and_style_match_full_restyle() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        let leaf = create(&mut doc, "div", &[("id", "leaf")]);
        let clean = create(&mut doc, "span", &[]);
        doc.append_child(doc.root(), body);
        doc.append_child(body, leaf);
        doc.append_child(body, clean);
        doc.add_author_stylesheet(".hot { color: red; } div { display: block; }");
        doc.resolve_styles();
        assert!(!doc.full_restyle_needed);
        assert_ne!(
            *computed_style(&doc, leaf).expect("leaf").get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );

        doc.set_attr(
            leaf,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            "hot",
        );
        doc.resolve_styles();
        let color = *computed_style(&doc, leaf).expect("leaf").get_color();
        assert_eq!(color, AbsoluteColor::srgb_legacy(255, 0, 0, 1.0));
        assert_eq!(
            computed_style(&doc, leaf).expect("leaf").get_box().display,
            Display::Block
        );
        let mut fresh = Document::new();
        let fresh_body = create(&mut fresh, "body", &[]);
        let fresh_leaf = create(&mut fresh, "div", &[("id", "leaf"), ("class", "hot")]);
        let fresh_clean = create(&mut fresh, "span", &[]);
        fresh.append_child(fresh.root(), fresh_body);
        fresh.append_child(fresh_body, fresh_leaf);
        fresh.append_child(fresh_body, fresh_clean);
        fresh.add_author_stylesheet(".hot { color: red; } div { display: block; }");
        fresh.resolve_styles();
        assert_eq!(
            color,
            *computed_style(&fresh, fresh_leaf)
                .expect("fresh leaf")
                .get_color()
        );

        doc.set_attr(
            leaf,
            LocalName::from("style"),
            NamespaceId::None,
            None,
            "color: green",
        );
        doc.resolve_styles();
        let style_color = *computed_style(&doc, leaf).expect("leaf").get_color();
        assert_eq!(style_color, AbsoluteColor::srgb_legacy(0, 128, 0, 1.0));
        fresh.set_attr(
            fresh_leaf,
            LocalName::from("style"),
            NamespaceId::None,
            None,
            "color: green",
        );
        fresh.resolve_styles();
        assert_eq!(
            style_color,
            *computed_style(&fresh, fresh_leaf)
                .expect("fresh leaf")
                .get_color()
        );
    }

    #[test]
    fn incremental_sibling_updates_match_adjacent_and_general_combinators() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        let first = create(&mut doc, "p", &[("class", "x")]);
        let second = create(&mut doc, "p", &[("class", "b")]);
        let third = create(&mut doc, "p", &[("class", "c")]);
        doc.append_child(doc.root(), body);
        doc.append_child(body, first);
        doc.append_child(body, second);
        doc.append_child(body, third);
        let css = ".a + .b { color: red; } .a ~ .c { color: green; }";
        doc.add_author_stylesheet(css);
        doc.resolve_styles();
        assert_ne!(
            *computed_style(&doc, second).expect("second").get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );

        doc.set_attr(
            first,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            "a",
        );
        doc.resolve_styles();
        assert_eq!(
            *computed_style(&doc, second).expect("second").get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );
        assert_eq!(
            *computed_style(&doc, third).expect("third").get_color(),
            AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
        );
        let mut fresh = Document::new();
        let fresh_body = create(&mut fresh, "body", &[]);
        let fresh_first = create(&mut fresh, "p", &[("class", "a")]);
        let fresh_second = create(&mut fresh, "p", &[("class", "b")]);
        let fresh_third = create(&mut fresh, "p", &[("class", "c")]);
        fresh.append_child(fresh.root(), fresh_body);
        fresh.append_child(fresh_body, fresh_first);
        fresh.append_child(fresh_body, fresh_second);
        fresh.append_child(fresh_body, fresh_third);
        fresh.add_author_stylesheet(css);
        fresh.resolve_styles();
        assert_eq!(
            *computed_style(&doc, second).expect("second").get_color(),
            *computed_style(&fresh, fresh_second)
                .expect("fresh second")
                .get_color()
        );
        assert_eq!(
            *computed_style(&doc, third).expect("third").get_color(),
            *computed_style(&fresh, fresh_third)
                .expect("fresh third")
                .get_color()
        );

        doc.set_attr(
            first,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            "z",
        );
        doc.resolve_styles();
        assert_ne!(
            *computed_style(&doc, second).expect("second").get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );
        assert_ne!(
            *computed_style(&doc, third).expect("third").get_color(),
            AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
        );
    }

    #[test]
    fn incremental_child_list_changes_update_empty_and_nth_child() {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        let box_el = create(&mut doc, "div", &[("class", "box")]);
        let child = create(&mut doc, "span", &[]);
        doc.append_child(doc.root(), body);
        doc.append_child(body, box_el);
        doc.append_child(box_el, child);
        let css = ".box:empty { display: none; } .box > span:nth-child(2) { color: red; }";
        doc.add_author_stylesheet(css);
        doc.resolve_styles();
        assert_ne!(
            computed_style(&doc, box_el).expect("box").get_box().display,
            Display::None
        );

        let second = create(&mut doc, "span", &[]);
        doc.append_child(box_el, second);
        doc.resolve_styles();
        assert_eq!(
            *computed_style(&doc, second).expect("second").get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
        );

        doc.remove_node(child);
        doc.remove_node(second);
        doc.resolve_styles();
        assert_eq!(
            computed_style(&doc, box_el).expect("box").get_box().display,
            Display::None
        );
    }

    #[test]
    fn template_contents_do_not_match_root_selector() {
        let mut doc = Document::new();
        let template = create(&mut doc, "template", &[]);
        let contents = doc.create_node(NodeKind::Document);
        doc.element_mut(template)
            .expect("template element")
            .ensure_rare()
            .template_contents = Some(contents);
        let inside = create(&mut doc, "div", &[]);
        doc.append_child(contents, inside);
        doc.append_child(doc.root(), template);
        let top = create(&mut doc, "div", &[]);
        doc.append_child(doc.root(), top);
        assert_eq!(matches_selector(&doc, inside, ":root"), Ok(false));
        assert_eq!(matches_selector(&doc, top, ":root"), Ok(true));
    }
}
