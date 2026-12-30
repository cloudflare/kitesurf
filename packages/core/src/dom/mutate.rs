// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM writes: batched ops, node creation, and attribute and text edits.

use html5ever::{local_name, ns, LocalName, Namespace, Prefix, QualName};
use serde::de::{self, MapAccess, Visitor};
use serde::Deserialize;
use std::fmt;
use wasm_bindgen::prelude::*;
use wave_dom::element::{AttrEntry, NamespaceId};
use wave_dom::{Document, NodeId, NodeKind};

use crate::dom::tree::children_parent;
use crate::wave_doc::WaveDoc;
use crate::{DomHandle, NodeHandleMap};

enum Op {
    SetAttribute {
        node: u32,
        name: String,
        value: String,
    },
    RemoveAttribute {
        node: u32,
        name: String,
    },
    SetTextContent {
        node: u32,
        text: String,
    },
    SetNodeText {
        node: u32,
        text: String,
    },
    // `scriptingOff` marks a node of a document with no browsing context, such as one from
    // createHTMLDocument: its markup parses with scripting off even in a scripted handle.
    SetInnerHtml {
        node: u32,
        html: String,
        scripting_off: bool,
    },
    AppendChildHtml {
        parent: u32,
        html: String,
    },
}

const OP_KINDS: &[&str] = &[
    "setAttribute",
    "removeAttribute",
    "setTextContent",
    "setNodeText",
    "setInnerHtml",
    "appendChildHtml",
];

fn set_field<T, E: de::Error>(slot: &mut Option<T>, value: T, key: &'static str) -> Result<(), E> {
    if slot.is_some() {
        return Err(E::duplicate_field(key));
    }
    *slot = Some(value);
    Ok(())
}

fn need_field<T, E: de::Error>(slot: Option<T>, key: &'static str) -> Result<T, E> {
    slot.ok_or_else(|| E::missing_field(key))
}

impl<'de> Deserialize<'de> for Op {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OpVisitor;
        impl<'de> Visitor<'de> for OpVisitor {
            type Value = Op;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a DOM operation object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Op, A::Error> {
                let mut kind: Option<String> = None;
                let mut node: Option<u32> = None;
                let mut parent: Option<u32> = None;
                let mut name: Option<String> = None;
                let mut value: Option<String> = None;
                let mut text: Option<String> = None;
                let mut html: Option<String> = None;
                let mut scripting_off: Option<bool> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "kind" => set_field(&mut kind, map.next_value()?, "kind")?,
                        "node" => set_field(&mut node, map.next_value()?, "node")?,
                        "parent" => set_field(&mut parent, map.next_value()?, "parent")?,
                        "name" => set_field(&mut name, map.next_value()?, "name")?,
                        "value" => set_field(&mut value, map.next_value()?, "value")?,
                        "text" => set_field(&mut text, map.next_value()?, "text")?,
                        "html" => set_field(&mut html, map.next_value()?, "html")?,
                        "scriptingOff" => {
                            set_field(&mut scripting_off, map.next_value()?, "scriptingOff")?
                        }
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }
                let kind = need_field(kind, "kind")?;
                match kind.as_str() {
                    "setAttribute" => Ok(Op::SetAttribute {
                        node: need_field(node, "node")?,
                        name: need_field(name, "name")?,
                        value: need_field(value, "value")?,
                    }),
                    "removeAttribute" => Ok(Op::RemoveAttribute {
                        node: need_field(node, "node")?,
                        name: need_field(name, "name")?,
                    }),
                    "setTextContent" => Ok(Op::SetTextContent {
                        node: need_field(node, "node")?,
                        text: need_field(text, "text")?,
                    }),
                    "setNodeText" => Ok(Op::SetNodeText {
                        node: need_field(node, "node")?,
                        text: need_field(text, "text")?,
                    }),
                    "setInnerHtml" => Ok(Op::SetInnerHtml {
                        node: need_field(node, "node")?,
                        html: need_field(html, "html")?,
                        scripting_off: scripting_off.unwrap_or(false),
                    }),
                    "appendChildHtml" => Ok(Op::AppendChildHtml {
                        parent: need_field(parent, "parent")?,
                        html: need_field(html, "html")?,
                    }),
                    other => Err(de::Error::unknown_variant(other, OP_KINDS)),
                }
            }
        }
        deserializer.deserialize_map(OpVisitor)
    }
}

fn apply_one(doc: &mut WaveDoc, node_handles: &NodeHandleMap, op: Op) -> Result<(), String> {
    match op {
        Op::SetAttribute { node, name, value } => {
            let node_id = resolve_op_target(node_handles, node, "setAttribute")?;
            let qname = attr_name_for_key(doc, node_id, &name);
            doc.note_svg_change(node_id);
            doc.set_attribute_by_qname(node_id, &qname, &value);
            refresh_link_attr(doc, node_id, &name);
            refresh_image_attr(doc, node_id, &name);
            Ok(())
        }
        Op::RemoveAttribute { node, name } => {
            let node_id = resolve_op_target(node_handles, node, "removeAttribute")?;
            let qname = attr_name_for_key(doc, node_id, &name);
            doc.note_svg_change(node_id);
            remove_attribute_in_order(doc, node_id, &qname);
            refresh_link_attr(doc, node_id, &name);
            refresh_image_attr(doc, node_id, &name);
            Ok(())
        }
        Op::SetTextContent { node, text } => {
            let nid = resolve_op_target(node_handles, node, "setTextContent")?;
            remove_all_children(doc, nid);
            if !text.is_empty() && can_have_children(doc, nid) {
                let tid = doc.create_text(&text);
                doc.append_child(nid, tid);
            }
            Ok(())
        }
        Op::SetNodeText { node, text } => {
            let nid = resolve_op_target(node_handles, node, "setNodeText")?;
            doc.set_text(nid, &text);
            doc.dom.release_scratch();
            Ok(())
        }
        Op::SetInnerHtml {
            node,
            html,
            scripting_off,
        } => {
            let node_id = resolve_op_target(node_handles, node, "setInnerHtml")?;
            let scripting = !scripting_off && doc.scripting();
            set_inner_html_detaching(doc, node_id, &html, scripting)?;
            Ok(())
        }
        Op::AppendChildHtml { parent, html } => {
            let parent_id = resolve_op_target(node_handles, parent, "appendChildHtml")?;
            let tmp = doc.create_element(local_name!("div"), NamespaceId::Html, None);
            doc.set_inner_html(tmp, &html);
            if can_have_children(doc, parent_id) {
                let child_ids = doc.children(tmp);
                for child_id in child_ids {
                    doc.append_child(parent_id, child_id);
                }
            }
            doc.remove_node(tmp);
            Ok(())
        }
    }
}

fn remove_all_children(doc: &mut WaveDoc, node: NodeId) {
    while let Some(child) = doc.links(node).and_then(|links| links.first_child()) {
        doc.detach_node(child);
    }
}

fn refresh_link_attr(doc: &mut WaveDoc, node: NodeId, name: &str) {
    if matches!(name, "rel" | "href" | "media" | "disabled") {
        doc.refresh_link_attributes(node);
    }
}

fn refresh_image_attr(doc: &mut WaveDoc, node: NodeId, name: &str) {
    if !matches!(name, "src" | "srcset" | "sizes" | "media" | "type") {
        return;
    }
    let (is_img, is_source) =
        doc.element(node)
            .filter(|el| el.ns().is_html())
            .map_or((false, false), |el| {
                let local = &**doc.tag_name(el);
                (
                    local == "img" && matches!(name, "src" | "srcset" | "sizes" | "loading"),
                    local == "source" && matches!(name, "srcset" | "sizes" | "media" | "type"),
                )
            });
    if is_img {
        doc.load_image_for_node(node);
        return;
    }
    if is_source {
        doc.reload_picture_for_source(node);
    }
}

/// Remove an attribute while keeping the order of the element's other attributes.
fn remove_attribute_in_order(doc: &mut WaveDoc, node_id: NodeId, qname: &QualName) -> bool {
    let entries: Vec<(QualName, String)> = {
        let Some(el) = doc.element(node_id) else {
            return false;
        };
        let attrs = doc.attr_pool().attrs(el);
        attrs
            .iter()
            .enumerate()
            .map(|(index, attr)| {
                let q = attr_qname_for_entry(doc, node_id, index, attr);
                let value = doc.strings().get(attr.value).to_string();
                (q, value)
            })
            .collect()
    };
    let Some(target) = entries
        .iter()
        .position(|(q, _)| q.local == qname.local && q.ns == qname.ns)
    else {
        return false;
    };
    // A write to `href` forgets the URL that a link requested. Here the attribute only goes and
    // comes back, and the loaded sheet still is the one from that URL.
    let keeps_sheet = !matches!(&*qname.local, "href" | "rel" | "disabled");
    let url = doc.dom.linked_stylesheet_url(node_id).map(str::to_owned);
    let url = url.filter(|_| keeps_sheet);
    // Removing from the tail keeps each removal at the end, so no swap moves the prefix.
    for (q, _) in entries[target + 1..].iter().rev() {
        doc.clear_attribute_by_qname(node_id, q);
    }
    let removed = doc.clear_attribute_by_qname(node_id, &entries[target].0);
    for (q, value) in &entries[target + 1..] {
        doc.set_attribute_by_qname(node_id, q, value);
    }
    if let Some(url) = url {
        doc.dom.set_linked_stylesheet_url(node_id, &url);
    }
    if removed && qname.ns.is_empty() && &*qname.local == "disabled" {
        doc.dom.note_enabled_link(node_id);
    }
    removed
}

fn set_inner_html_detaching(
    doc: &mut WaveDoc,
    node: NodeId,
    html: &str,
    scripting: bool,
) -> Result<(), String> {
    let kind = doc.links(node).map(|links| links.kind);
    let (context_local, context_ns, target) = match kind {
        Some(NodeKind::Element) => {
            let el = doc.element(node).ok_or("setInnerHtml: not an element")?;
            // dom-shim backs a template's content with an element of this name. Its markup parses
            // in the context of the template, so that a bare `<tr>` survives.
            let local = if &**doc.tag_name(el) == "#document-fragment" {
                local_name!("template")
            } else {
                doc.tag_name(el).clone()
            };
            let ns = el.ns();
            let target = if el.ns().is_html() && &**doc.tag_name(el) == "template" {
                el.template_contents().unwrap_or(node)
            } else {
                node
            };
            (local, ns, target)
        }
        Some(NodeKind::ShadowRoot) => {
            let host = doc
                .shadow_root_data(node)
                .map(|data| data.host)
                .ok_or("setInnerHtml: missing shadow host")?;
            let el = doc
                .element(host)
                .ok_or("setInnerHtml: missing shadow host")?;
            (doc.tag_name(el).clone(), el.ns(), node)
        }
        Some(NodeKind::Document) => (
            LocalName::from("body"),
            wave_dom::element::NamespaceId::Html,
            node,
        ),
        _ => return Err("setInnerHtml: invalid target".to_string()),
    };
    while let Some(child) = doc.links(target).and_then(|links| links.first_child()) {
        doc.detach_node(child);
    }
    wave_dom::parse::parse_fragment_into(doc, target, html, context_local, context_ns, scripting);
    doc.mark_node_dirty(target, true, true);
    doc.mark_damage(wave_dom::Damage::ALL);
    let children: Vec<NodeId> = doc.children(target);
    for child in children {
        doc.scan_inserted_subtree(child);
    }
    Ok(())
}

fn resolve_op_target(
    node_handles: &NodeHandleMap,
    node: u32,
    op_name: &str,
) -> Result<NodeId, String> {
    node_handles
        .resolve(node)
        .ok_or_else(|| format!("{op_name}: node id {node} does not exist (stale or never created)"))
}

fn check_op_targets(doc: &Document, node_handles: &NodeHandleMap, op: &Op) -> Result<(), String> {
    let (target, op_name): (u32, &'static str) = match op {
        Op::SetAttribute { node, .. } => (*node, "setAttribute"),
        Op::RemoveAttribute { node, .. } => (*node, "removeAttribute"),
        Op::SetTextContent { node, .. } => (*node, "setTextContent"),
        Op::SetNodeText { node, .. } => (*node, "setNodeText"),
        Op::SetInnerHtml { node, .. } => (*node, "setInnerHtml"),
        Op::AppendChildHtml { parent, .. } => (*parent, "appendChildHtml"),
    };
    if node_handles
        .resolve(target)
        .is_some_and(|id| doc.links(id).is_some())
    {
        Ok(())
    } else {
        Err(format!(
            "{op_name}: node id {target} does not exist (stale or never created)"
        ))
    }
}

fn attr_qname(name: &str) -> QualName {
    QualName::new(None, Namespace::from(""), LocalName::from(name))
}

/// Map a namespace URI to the atom the DOM uses. Kept in one place so element
/// creation and namespaced attribute writes agree on HTML, SVG, MathML, XML,
/// and XMLNS.
fn namespace_atom(namespace_uri: &str) -> Namespace {
    if namespace_uri.is_empty() {
        ns!()
    } else if namespace_uri == "http://www.w3.org/1999/xhtml" {
        ns!(html)
    } else if namespace_uri == "http://www.w3.org/2000/svg" {
        ns!(svg)
    } else if namespace_uri == "http://www.w3.org/1998/Math/MathML" {
        ns!(mathml)
    } else if namespace_uri == "http://www.w3.org/XML/1998/namespace" {
        ns!(xml)
    } else if namespace_uri == "http://www.w3.org/2000/xmlns/" {
        ns!(xmlns)
    } else {
        Namespace::from(namespace_uri)
    }
}

/// Split a qualified name into its prefix and local name, keeping the
/// namespace the caller supplied.
fn qual_name_for(namespace_uri: &str, qualified_name: &str) -> QualName {
    let (prefix, local) = match qualified_name.split_once(':') {
        Some((p, l)) if !p.is_empty() && !l.is_empty() => (Some(Prefix::from(p)), l),
        _ => (None, qualified_name),
    };
    QualName::new(
        prefix,
        namespace_atom(namespace_uri),
        LocalName::from(local),
    )
}

fn create_element_from_qname(doc: &mut Document, qname: QualName) -> NodeId {
    let ns = NamespaceId::from_markup5ever(&qname.ns);
    let custom = (ns == NamespaceId::Custom).then_some(qname.ns);
    let id = doc.create_element(qname.local, ns, qname.prefix);
    if let Some(custom) = custom {
        doc.set_element_custom_namespace(id, custom);
    }
    id
}

/// Match shim keys against stored qualified names (`prefix:local` or `local`).
/// `crate::js::dom_fastpath::attr_lookup` uses the same prefix rule after HTML lowercasing.
fn attr_matches_key(doc: &Document, attr: &AttrEntry, prefix: Option<&Prefix>, key: &str) -> bool {
    let local = doc.attr_pool().names.name(attr.name);
    match prefix {
        None => &**local == key,
        Some(prefix) => key
            .strip_prefix(&**prefix)
            .and_then(|rest| rest.strip_prefix(':'))
            .is_some_and(|rest| rest == &**local),
    }
}

fn attr_qname_for_entry(
    doc: &Document,
    node_id: NodeId,
    attr_index: usize,
    attr: &AttrEntry,
) -> QualName {
    let prefix = doc.attr_prefix(node_id, attr_index).cloned();
    let pool = doc.attr_pool();
    let local = pool.names.name(attr.name);
    let ns = if attr.name.ns() == NamespaceId::Custom {
        let Some(el) = doc.element(node_id) else {
            return QualName::new(prefix, Namespace::from(""), local.clone());
        };
        let slot = el.attr_start.saturating_add(attr_index as u32);
        pool.custom_attr_ns(slot).cloned().unwrap_or_default()
    } else {
        attr.name.ns().to_markup5ever()
    };
    QualName::new(prefix, ns, local.clone())
}

fn attr_name_for_key(doc: &Document, node_id: NodeId, key: &str) -> QualName {
    let Some(el) = doc.element(node_id) else {
        return attr_qname(key);
    };
    let attrs = doc.attr_pool().attrs(el);
    for (index, attr) in attrs.iter().enumerate() {
        let prefix = doc.attr_prefix(node_id, index);
        if attr_matches_key(doc, attr, prefix, key) {
            return attr_qname_for_entry(doc, node_id, index, attr);
        }
    }
    attr_qname(key)
}

// Bit flags packed into `cloneSubtree`'s return value so JS skips post-clone walks.
const CLONE_HAS_CHILDREN: u32 = 1 << 0;
const CLONE_HAS_COMMENT: u32 = 1 << 1;
const CLONE_HAS_SCRIPT: u32 = 1 << 2;
const CLONE_HAS_CONTROL: u32 = 1 << 3;
const CLONE_HAS_TEMPLATE: u32 = 1 << 4;

fn clone_node_flags(doc: &Document, id: NodeId) -> u32 {
    let Some(links) = doc.links(id) else {
        return 0;
    };
    match links.kind {
        NodeKind::Comment => CLONE_HAS_COMMENT,
        NodeKind::Element => {
            let Some(el) = doc.element(id) else {
                return 0;
            };
            if el.ns().is_html() && &**doc.tag_name(el) == "template" {
                return CLONE_HAS_TEMPLATE;
            }
            let local = &**doc.tag_name(el);
            if local.eq_ignore_ascii_case("script") {
                CLONE_HAS_SCRIPT
            } else if local.eq_ignore_ascii_case("input") || local.eq_ignore_ascii_case("textarea")
            {
                CLONE_HAS_CONTROL
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn clone_subtree_flags(doc: &Document, root: NodeId) -> u32 {
    let mut flags = clone_node_flags(doc, root);
    let Some(first) = doc
        .links(children_parent(doc, root))
        .and_then(|links| links.first_child())
    else {
        return flags;
    };
    flags |= CLONE_HAS_CHILDREN;
    let all = CLONE_HAS_CHILDREN
        | CLONE_HAS_COMMENT
        | CLONE_HAS_SCRIPT
        | CLONE_HAS_CONTROL
        | CLONE_HAS_TEMPLATE;
    let mut stack = Vec::new();
    let mut current = Some(first);
    while let Some(id) = current {
        if let Some(next) = doc.links(id).and_then(|links| links.next_sibling) {
            stack.push(next);
        }
        flags |= clone_node_flags(doc, id);
        if flags == all {
            break;
        }
        let child = doc
            .links(children_parent(doc, id))
            .and_then(|links| links.first_child());
        current = child.or_else(|| stack.pop());
    }
    flags
}

fn can_have_children(doc: &Document, node: NodeId) -> bool {
    doc.links(node).is_some_and(|links| {
        matches!(
            links.kind,
            NodeKind::Document | NodeKind::Element | NodeKind::ShadowRoot
        )
    })
}

const INSERT_FALLBACK: f64 = -1.0;
const INSERT_FLAG_WAS_MOVED: u32 = 4;
const INSERT_FLAG_IN_DETACHED_PARENT: u32 = 8;
const REPLACE_FALLBACK: f64 = -1.0;
const REPLACE_NO_PARENT: f64 = -2.0;
const REPLACE_FLAG_OLD_HAS_NAMES: u32 = 16;
const REPLACE_FLAG_OLD_IN_DETACHED_PARENT: u32 = 32;
const REMOVE_FALLBACK: i32 = -1;

fn is_inclusive_ancestor_node(doc: &Document, ancestor: NodeId, mut cur: NodeId) -> bool {
    if doc.links(ancestor).is_none() {
        return false;
    }
    while cur != ancestor {
        let Some(links) = doc.links(cur) else {
            return false;
        };
        let next = links.parent.or_else(|| {
            (links.kind == NodeKind::ShadowRoot)
                .then(|| doc.shadow_root_data(cur).map(|data| data.host))
                .flatten()
        });
        let Some(parent) = next else {
            return false;
        };
        cur = parent;
    }
    true
}

impl DomHandle {
    #[inline(never)]
    fn write_node(&self, node_id: u32) -> Option<(NodeId, std::cell::RefMut<'_, WaveDoc>)> {
        let id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow_mut().ok()?;
        Some((id, doc))
    }

    #[inline(never)]
    pub(crate) fn borrow_doc_mut(&self) -> Option<std::cell::RefMut<'_, WaveDoc>> {
        self.doc.try_borrow_mut().ok()
    }

    /// Borrow the document, reject a node id whose links are gone, and mark layout dirty.
    fn mutate_node(&self, node_id: u32, f: impl FnOnce(&mut WaveDoc, NodeId)) -> bool {
        let Some((node_id, mut doc)) = self.write_node(node_id) else {
            return false;
        };
        if doc.links(node_id).is_none() {
            return false;
        }
        f(&mut doc, node_id);
        self.layout_dirty.set(true);
        true
    }
}

const RECLAIM_FLAG_PENDING: u32 = 1 << 28;
const RECLAIM_FLAG_GONE: u32 = 1 << 29;
const RECLAIM_FLAG_HAS_NAMES: u32 = 1 << 30;
const RECLAIM_FLAG_OVERFLOW: u32 = 1 << 31;
const RECLAIM_MAX_VISIT_NODES: usize = 16_384;

fn is_detached_root(doc: &Document, doc_root: NodeId, root: NodeId) -> bool {
    if root == doc_root {
        return false;
    }
    let Some(links) = doc.links(root) else {
        return false;
    };
    links.parent.is_none() && doc.shadow_root_data(root).is_none()
}

fn push_subtree_children(doc: &Document, id: NodeId, stack: &mut Vec<NodeId>) {
    if let Some(links) = doc.links(id) {
        let mut child = links.first_child();
        while let Some(cid) = child {
            stack.push(cid);
            child = doc.links(cid).and_then(|l| l.next_sibling);
        }
    }
    if let Some(shadow) = doc.attached_shadow_root_id(id) {
        stack.push(shadow);
    }
    if let Some(tpl) = doc.template_contents(id) {
        stack.push(tpl);
    }
}

fn has_unprefixed_id(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let pool = doc.attr_pool();
    let attrs = pool.attrs(el);
    for (index, attr) in attrs.iter().enumerate() {
        if doc.attr_prefix(node, index).is_none()
            && attr.name.ns() == NamespaceId::None
            && pool.names.name(attr.name) == &local_name!("id")
            && !doc.strings().get(attr.value).is_empty()
        {
            return true;
        }
    }
    false
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "applyOps")]
    pub fn apply_ops(&self, json: &str) -> Result<u32, JsError> {
        let _ks_span = tracing::info_span!("wasm.apply_ops", json_bytes = json.len()).entered();
        let ops: Vec<Op> = serde_json::from_str(json)
            .map_err(|e| JsError::new(&format!("apply_ops: bad JSON: {e}")))?;
        let mut applied: u32 = 0;
        let mut errors: Vec<String> = Vec::new();

        let Some(mut doc) = self.borrow_doc_mut() else {
            return Ok(0);
        };

        for op in ops {
            if let Err(e) = check_op_targets(&doc, &self.node_handles.borrow(), &op) {
                errors.push(e);
                continue;
            }
            match apply_one(&mut doc, &self.node_handles.borrow(), op) {
                Ok(()) => applied += 1,
                Err(e) => errors.push(e),
            }
        }

        if applied > 0 {
            self.layout_dirty.set(true);
        }
        if applied == 0 && !errors.is_empty() {
            return Err(JsError::new(&format!(
                "all ops failed: {}",
                errors.join("; ")
            )));
        }
        Ok(applied)
    }

    /// Sets the custom element name that a script creates a built-in element with, which is no
    /// attribute of the element.
    #[wasm_bindgen(js_name = "setIsValue")]
    pub fn set_is_value(&self, node_id: u32, value: &str) -> bool {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        self.doc
            .try_borrow_mut()
            .is_ok_and(|mut doc| doc.set_is_value(node_id, value))
    }

    #[wasm_bindgen(js_name = "setAttribute")]
    pub fn set_attribute(&self, node_id: u32, name: &str, value: &str) -> bool {
        let Some((node_id, mut doc)) = self.write_node(node_id) else {
            return false;
        };
        if doc.links(node_id).is_none() {
            drop(doc);
            return false;
        }
        let qname = attr_name_for_key(&doc, node_id, name);
        let outcome = doc.set_attribute_by_qname_outcome(node_id, &qname, value);
        if outcome == wave_dom::SetAttrOutcome::Changed {
            if doc.element(node_id).is_some_and(|el| el.ns().is_svg()) {
                doc.note_svg_change(node_id);
            }
            self.layout_dirty.set(true);
        }
        refresh_link_attr(&mut doc, node_id, name);
        refresh_image_attr(&mut doc, node_id, name);
        drop(doc);
        true
    }

    /// Write an attribute with its real namespace. The shim calls this for
    /// `setAttributeNS`, which otherwise reaches the tree as a literal qualified
    /// name: `setAttributeNS(XML, "xml:lang", ...)` would be indistinguishable
    /// from an HTML `xml:lang` attribute that `:lang()` must ignore.
    #[wasm_bindgen(js_name = "setAttributeNS")]
    pub fn set_attribute_ns(
        &self,
        node_id: u32,
        namespace_uri: &str,
        qualified_name: &str,
        value: &str,
    ) -> bool {
        self.mutate_node(node_id, |doc, node_id| {
            let qname = qual_name_for(namespace_uri, qualified_name);
            doc.note_svg_change(node_id);
            doc.set_attribute_by_qname(node_id, &qname, value);
            if namespace_uri.is_empty() {
                refresh_link_attr(doc, node_id, qualified_name);
                refresh_image_attr(doc, node_id, qualified_name);
            }
        })
    }

    #[wasm_bindgen(js_name = "removeAttribute")]
    pub fn remove_attribute(&self, node_id: u32, name: &str) -> bool {
        self.mutate_node(node_id, |doc, node_id| {
            let qname = attr_name_for_key(doc, node_id, name);
            doc.note_svg_change(node_id);
            remove_attribute_in_order(doc, node_id, &qname);
            refresh_link_attr(doc, node_id, name);
            refresh_image_attr(doc, node_id, name);
        })
    }

    #[wasm_bindgen(js_name = "setSelectLabel")]
    pub fn set_select_label(&self, node_id: u32, text: Option<String>) -> bool {
        self.mutate_node(node_id, |doc, node_id| {
            doc.set_select_label(node_id, text.as_deref());
        })
    }

    #[wasm_bindgen(js_name = "createElementVerbatim")]
    pub fn create_element_verbatim(&self, local_name: &str, namespace_uri: &str) -> u32 {
        let qname = QualName::new(
            None,
            namespace_atom(namespace_uri),
            LocalName::from(local_name),
        );
        let Some(mut doc) = self.borrow_doc_mut() else {
            return 0;
        };
        let id = create_element_from_qname(&mut doc, qname);
        self.external_node_id(id)
    }

    #[wasm_bindgen(js_name = "createElement")]
    pub fn create_element(&self, tag_name: &str) -> u32 {
        let Some(mut doc) = self.borrow_doc_mut() else {
            return 0;
        };
        let id = doc.create_element(
            LocalName::from(tag_name.to_lowercase().as_str()),
            NamespaceId::Html,
            None,
        );
        self.external_node_id(id)
    }

    #[wasm_bindgen(js_name = "createElementNS")]
    pub fn create_element_ns(&self, namespace_uri: &str, qualified_name: &str) -> u32 {
        let qname = qual_name_for(namespace_uri, qualified_name);
        let Some(mut doc) = self.borrow_doc_mut() else {
            return 0;
        };
        let id = create_element_from_qname(&mut doc, qname);
        self.external_node_id(id)
    }

    #[wasm_bindgen(js_name = "createTextNode")]
    pub fn create_text_node(&self, text: &str) -> u32 {
        let Some(mut doc) = self.borrow_doc_mut() else {
            return 0;
        };
        let id = doc.create_text(text);
        self.external_node_id(id)
    }

    #[wasm_bindgen(js_name = "createComment")]
    pub fn create_comment(&self, text: &str) -> u32 {
        let Some(mut doc) = self.borrow_doc_mut() else {
            return 0;
        };
        let id = doc.create_comment(text);
        self.external_node_id(id)
    }

    #[wasm_bindgen(js_name = "setCommentData")]
    pub fn set_comment_data(&self, node_id: u32, text: &str) -> bool {
        let Some((internal_id, mut doc)) = self.write_node(node_id) else {
            return false;
        };
        if !doc
            .links(internal_id)
            .is_some_and(|links| links.kind == NodeKind::Comment)
        {
            return false;
        }
        doc.set_text(internal_id, text)
    }

    /// Copies the subtree at `source_id` in `source` into this document, unattached, with every
    /// element and attribute name's namespace and prefix. Returns the copies' element ids, the
    /// root's first, or nothing when the node is missing or not an element.
    #[wasm_bindgen(js_name = "importSubtree")]
    pub fn import_subtree(&self, source: &DomHandle, source_id: u32) -> Vec<u32> {
        let Some(source_root) = source.resolve_node_id(source_id) else {
            return Vec::new();
        };
        let (Ok(from), Ok(mut to)) = (source.doc.try_borrow(), self.doc.try_borrow_mut()) else {
            return Vec::new();
        };
        if !from
            .links(source_root)
            .is_some_and(|links| links.kind == NodeKind::Element)
        {
            return Vec::new();
        }
        let mut elements = Vec::new();
        // An explicit stack, so a deeply nested subtree cannot overflow the wasm stack.
        let mut pending: Vec<(NodeId, Option<NodeId>)> = vec![(source_root, None)];
        while let Some((from_id, parent)) = pending.pop() {
            let Some(kind) = from.links(from_id).map(|links| links.kind) else {
                continue;
            };
            let id = match kind {
                NodeKind::Element => {
                    let Some(data) = from.element(from_id) else {
                        continue;
                    };
                    let qname = QualName::new(
                        data.prefix().cloned(),
                        from.element_namespace(from_id).unwrap_or_default(),
                        from.tag_name(data).clone(),
                    );
                    let id = create_element_from_qname(&mut to, qname);
                    copy_attributes(&from, &mut to, from_id, id);
                    elements.push(id);
                    id
                }
                NodeKind::Text => to.create_text(from.text(from_id).unwrap_or_default()),
                NodeKind::Comment => to.create_comment(from.text(from_id).unwrap_or_default()),
                _ => continue,
            };
            if let Some(parent) = parent {
                to.append_child(parent, id);
            }
            // A template's content becomes its children, as in markup that was just parsed.
            // The shim moves them into the content when a page reads it.
            let children = from.children(children_parent(&from, from_id));
            pending.extend(children.into_iter().rev().map(|child| (child, Some(id))));
        }
        drop(to);
        drop(from);
        elements
            .into_iter()
            .map(|id| self.external_node_id(id))
            .collect()
    }

    #[wasm_bindgen(js_name = "deepCloneNode")]
    pub fn deep_clone_node(&self, node_id: u32) -> u32 {
        let Some((source_id, mut doc)) = self.write_node(node_id) else {
            return 0;
        };
        if doc.links(source_id).is_none() {
            return 0;
        }
        let id = doc.deep_clone_node(source_id);
        self.external_node_id(id)
    }

    /// Deep-clones `node_id` and packs `(clone_id << 8) | flags` into an exact f64, or 0 on error.
    #[wasm_bindgen(js_name = "cloneSubtree")]
    pub fn clone_subtree(&self, node_id: u32) -> f64 {
        let Some((source_id, mut doc)) = self.write_node(node_id) else {
            return 0.0;
        };
        if doc
            .links(source_id)
            .is_none_or(|links| links.kind == NodeKind::ShadowRoot)
        {
            drop(doc);
            return 0.0;
        }
        let id = doc.deep_clone_node(source_id);
        let flags = clone_subtree_flags(&doc, id);
        drop(doc);
        let ext = self.external_node_id(id);
        ((u64::from(ext) << 8) | u64::from(flags)) as f64
    }

    #[wasm_bindgen(js_name = "appendChildNode")]
    pub fn append_child_node(&self, parent_id: u32, child_id: u32) -> bool {
        let (Some(parent_id), Some(child_id)) = (
            self.resolve_node_id(parent_id),
            self.resolve_node_id(child_id),
        ) else {
            return false;
        };
        let Some(mut doc) = self.borrow_doc_mut() else {
            return false;
        };
        if !can_have_children(&doc, parent_id) || doc.links(child_id).is_none() {
            drop(doc);
            return false;
        }
        self.link_child_inner(&mut doc, parent_id, child_id, None);
        drop(doc);
        true
    }

    #[wasm_bindgen(js_name = "insertBeforeNode")]
    pub fn insert_before_node(&self, parent_id: u32, new_child_id: u32, ref_child_id: u32) -> bool {
        let (Some(parent_id), Some(new_child_id)) = (
            self.resolve_node_id(parent_id),
            self.resolve_node_id(new_child_id),
        ) else {
            return false;
        };
        let ref_node_id = (ref_child_id != 0)
            .then(|| self.resolve_node_id(ref_child_id))
            .flatten();
        let Some(mut doc) = self.borrow_doc_mut() else {
            return false;
        };
        if !can_have_children(&doc, parent_id)
            || doc.links(new_child_id).is_none()
            || (ref_child_id != 0 && ref_node_id.is_none_or(|id| doc.links(id).is_none()))
        {
            drop(doc);
            return false;
        }
        let effective_ref = if ref_child_id == 0 { None } else { ref_node_id };
        self.link_child_inner(&mut doc, parent_id, new_child_id, effective_ref);
        drop(doc);
        true
    }

    /// Validates ancestry and reference parent, inserts or moves `child_id` under `parent_id`,
    /// and packs `(old_parent + 1) << 4 | flags` into an exact f64, or -1 without mutating.
    #[wasm_bindgen(js_name = "insertChildNode")]
    pub fn insert_child_node(
        &self,
        parent_id: u32,
        child_id: u32,
        ref_child_id: i32,
        want_content: bool,
        check_detached: bool,
    ) -> f64 {
        let (Some(parent), Some(child)) = (
            self.resolve_node_id(parent_id),
            self.resolve_node_id(child_id),
        ) else {
            return INSERT_FALLBACK;
        };
        let ref_resolved = if ref_child_id < 0 {
            None
        } else {
            let Ok(ref_ext) = u32::try_from(ref_child_id) else {
                return INSERT_FALLBACK;
            };
            Some(self.resolve_node_id(ref_ext))
        };
        let Some(mut doc) = self.borrow_doc_mut() else {
            return INSERT_FALLBACK;
        };
        if !can_have_children(&doc, parent) {
            drop(doc);
            return INSERT_FALLBACK;
        }
        let Some(child_links) = doc.links(child).cloned() else {
            drop(doc);
            return INSERT_FALLBACK;
        };
        let is_leaf = child_links.first_child().is_none()
            && doc.attached_shadow_root_id(child).is_none()
            && doc.template_contents(child).is_none()
            && self.template_contents.borrow().get(&child).is_none();
        if parent == child || (!is_leaf && is_inclusive_ancestor_node(&doc, child, parent)) {
            drop(doc);
            return INSERT_FALLBACK;
        }
        let effective_ref = match ref_resolved {
            None => None,
            Some(None) => {
                drop(doc);
                return INSERT_FALLBACK;
            }
            Some(Some(ref_node)) => {
                if doc.links(ref_node).and_then(|links| links.parent) != Some(parent) {
                    drop(doc);
                    return INSERT_FALLBACK;
                }
                if ref_node == child {
                    child_links.next_sibling
                } else {
                    Some(ref_node)
                }
            }
        };
        let old_parent = child_links.parent;
        let was_moved = old_parent.is_some();
        let in_detached_parent =
            check_detached && old_parent.is_some_and(|old| !doc.is_in_document(old));
        self.link_child_inner(&mut doc, parent, child, effective_ref);
        let content = if want_content {
            crate::dom::tree::subtree_content_of(&doc, child, !was_moved)
        } else {
            0
        };
        drop(doc);
        let mut flags = content;
        if was_moved {
            flags |= INSERT_FLAG_WAS_MOVED;
        }
        if in_detached_parent {
            flags |= INSERT_FLAG_IN_DETACHED_PARENT;
        }
        let old_parent_field: u64 = match old_parent {
            None => 0,
            Some(old) if old == parent => u64::from(parent_id) + 1,
            Some(old) => u64::from(self.external_node_id(old)) + 1,
        };
        ((old_parent_field << 4) | u64::from(flags)) as f64
    }

    /// Validates `child_id` is a child of `parent_id` with no pre-removal resource hooks,
    /// detaches it, and returns `HAS_NAMES | IN_DETACHED_PARENT`, or -1 without mutating.
    #[wasm_bindgen(js_name = "removeChildNode")]
    pub fn remove_child_node(
        &self,
        parent_id: u32,
        child_id: u32,
        want_content: bool,
        check_detached: bool,
    ) -> i32 {
        let (Some(parent), Some(child)) = (
            self.resolve_node_id(parent_id),
            self.resolve_node_id(child_id),
        ) else {
            return REMOVE_FALLBACK;
        };
        let Some(mut doc) = self.borrow_doc_mut() else {
            return REMOVE_FALLBACK;
        };
        if doc.links(parent).is_none()
            || doc.links(child).and_then(|links| links.parent) != Some(parent)
        {
            drop(doc);
            return REMOVE_FALLBACK;
        }
        let content = if want_content {
            crate::dom::tree::subtree_content_of(&doc, child, false)
        } else {
            0
        };
        if (content & crate::dom::tree::HAS_RESOURCES) != 0 {
            drop(doc);
            return REMOVE_FALLBACK;
        }
        let in_detached_parent = check_detached && !doc.is_in_document(parent);
        self.detach_node_inner(&mut doc, child);
        drop(doc);
        let mut flags = content;
        if in_detached_parent {
            flags |= INSERT_FLAG_IN_DETACHED_PARENT;
        }
        i32::try_from(flags).unwrap_or(0)
    }

    /// Detaches every child of `parent_id` in one pass, returning `[flags, ...child_ids]`
    /// or an empty vec without mutating when the caller must take the general path.
    #[wasm_bindgen(js_name = "clearChildren")]
    pub fn clear_children(
        &self,
        parent_id: u32,
        want_names: bool,
        forbid_iframes: bool,
        check_detached: bool,
    ) -> Vec<u32> {
        let Some((parent, mut doc)) = self.write_node(parent_id) else {
            return Vec::new();
        };
        if !can_have_children(&doc, parent) {
            drop(doc);
            return Vec::new();
        }
        if forbid_iframes && doc.has_iframe_elements() {
            drop(doc);
            return Vec::new();
        }
        let has_names = want_names && doc.has_id_descendant(parent);
        let in_detached_parent = check_detached && !doc.is_in_document(parent);
        let detached = doc.detach_all_children(parent);
        drop(doc);
        if !detached.is_empty() {
            self.layout_dirty.set(true);
        }
        let mut flags: u32 = 0;
        if has_names {
            flags |= 1;
        }
        if in_detached_parent {
            flags |= INSERT_FLAG_IN_DETACHED_PARENT;
        }
        let mut out = Vec::with_capacity(detached.len() + 1);
        out.push(flags);
        let mut handles = self.node_handles.borrow_mut();
        for id in detached {
            out.push(handles.external_for(id));
        }
        drop(handles);
        out
    }

    /// Records that `contents_id` holds the content of the template `template_id`, which the
    /// caller moved there. Serialization then writes that content inside the template.
    #[wasm_bindgen(js_name = "setTemplateContents")]
    pub fn set_template_contents(&self, template_id: u32, contents_id: u32) -> bool {
        let (Some(template), Some(contents)) = (
            self.resolve_node_id(template_id),
            self.resolve_node_id(contents_id),
        ) else {
            return false;
        };
        let Some(doc) = self.borrow_doc() else {
            return false;
        };
        let valid = doc.is_html_tag(template, &local_name!("template"))
            && template != contents
            && contents != doc.root()
            && !is_inclusive_ancestor_node(&doc, template, contents)
            && !is_inclusive_ancestor_node(&doc, contents, template);
        if !valid {
            return false;
        }
        drop(doc);
        self.template_contents
            .borrow_mut()
            .insert(template, contents);
        true
    }

    /// The node that holds the content of a template element, or `undefined` for another node. A
    /// template that a script or the XML parser made has its children there from now on.
    #[wasm_bindgen(js_name = "templateContents")]
    pub fn template_contents_id(&self, node_id: u32) -> Option<u32> {
        let (node_id, mut doc) = self.write_node(node_id)?;
        let element = doc.element(node_id)?;
        if !element.ns().is_html() || &**doc.tag_name(element) != "template" {
            return None;
        }
        let known = element.template_contents();
        let contents = known.unwrap_or_else(|| doc.create_node(NodeKind::Document));
        if known.is_none() {
            doc.set_template_contents(node_id, Some(contents));
            for child in doc.children(node_id) {
                doc.append_child(contents, child);
            }
        }
        drop(doc);
        Some(self.external_node_id(contents))
    }

    #[wasm_bindgen(js_name = "removeNode")]
    pub fn remove_node(&self, node_id: u32) -> bool {
        let Some((node_id, mut doc)) = self.write_node(node_id) else {
            return false;
        };
        if doc
            .links(node_id)
            .is_none_or(|links| links.kind == NodeKind::ShadowRoot)
        {
            drop(doc);
            return false;
        }
        self.detach_node_inner(&mut doc, node_id);
        drop(doc);
        true
    }

    #[wasm_bindgen(js_name = "dropNode")]
    pub fn drop_node(&self, node_id: u32) -> bool {
        self.drop_node_inner(node_id)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn drop_node_inner(&self, node_id: u32) -> bool {
        let Some((node_id, mut doc)) = self.write_node(node_id) else {
            return false;
        };
        let Some(root_id) = self.resolve_node_id(0) else {
            return false;
        };
        if node_id == root_id || doc.links(node_id).is_none() {
            return false;
        }
        doc.on_subtree_detached(node_id);
        let mut node_handles = self.node_handles.borrow_mut();
        let mut template_contents = self.template_contents.borrow_mut();
        doc.remove_and_drop_node_with(node_id, &mut |dropped| {
            node_handles.retire(dropped);
            template_contents.remove(&dropped);
        });
        drop(node_handles);
        drop(template_contents);
        doc.dom.release_scratch();
        self.layout_dirty.set(true);
        true
    }

    /// Lists existing external ids for each eligible detached root up to `max_ids` total ids.
    /// Format: `[processed_count, (root, flags_or_count, ...ids)*]`.
    #[wasm_bindgen(js_name = "reclaimCandidates")]
    pub fn reclaim_candidates(&self, roots: Vec<u32>, max_ids: u32) -> Vec<u32> {
        let mut out = vec![0u32];
        if roots.is_empty() {
            return out;
        }
        let Some(doc_root) = self.resolve_node_id(0) else {
            return out;
        };
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return out,
        };
        let mut handles = self.node_handles.borrow_mut();
        let has_pending_images = doc.pending_images_count() > 0;
        let max_ids = max_ids as usize;
        let mut emitted_ids: usize = 0;
        let mut visited_nodes: usize = 0;
        let mut processed: u32 = 0;
        let mut stack = Vec::new();
        let mut root_ids = Vec::new();

        for (index, ext_root) in roots.into_iter().enumerate() {
            if index > 0 && (emitted_ids >= max_ids || visited_nodes >= RECLAIM_MAX_VISIT_NODES) {
                break;
            }
            let Some(root) = handles.resolve(ext_root) else {
                out.push(ext_root);
                out.push(RECLAIM_FLAG_GONE);
                processed += 1;
                continue;
            };
            if !is_detached_root(&doc, doc_root, root) {
                out.push(ext_root);
                out.push(RECLAIM_FLAG_GONE);
                processed += 1;
                continue;
            }
            stack.clear();
            root_ids.clear();
            stack.push(root);
            let mut has_pending = false;
            let mut has_names = false;
            let mut overflowed = false;
            let mut root_visited: usize = 0;

            while let Some(id) = stack.pop() {
                root_visited += 1;
                if has_pending_images && doc.node_has_pending_image(id) {
                    has_pending = true;
                    break;
                }
                let node_has_id = has_unprefixed_id(&doc, id);
                if node_has_id {
                    has_names = true;
                }
                let ext = handles
                    .existing_external(id)
                    .or_else(|| node_has_id.then(|| handles.external_for(id)));
                if let Some(ext) = ext {
                    if root_ids.len() >= max_ids {
                        overflowed = true;
                        break;
                    }
                    root_ids.push(ext);
                }
                push_subtree_children(&doc, id, &mut stack);
            }

            if has_pending {
                out.push(ext_root);
                out.push(RECLAIM_FLAG_PENDING);
                visited_nodes += root_visited;
                processed += 1;
                continue;
            }
            if overflowed {
                if index > 0 {
                    break;
                }
                out.push(ext_root);
                out.push(RECLAIM_FLAG_OVERFLOW);
                processed += 1;
                break;
            }
            if index > 0 && emitted_ids + root_ids.len() > max_ids {
                break;
            }
            let mut meta = u32::try_from(root_ids.len()).unwrap_or(0);
            if has_names {
                meta |= RECLAIM_FLAG_HAS_NAMES;
            }
            out.push(ext_root);
            out.push(meta);
            out.extend_from_slice(&root_ids);
            emitted_ids += root_ids.len();
            visited_nodes += root_visited;
            processed += 1;
        }

        drop(handles);
        drop(doc);
        out[0] = processed;
        out
    }

    /// Drops each detached root in `roots` that is still a detached non-shadow root without
    /// pending images, retiring handles once. Returns external ids of dropped roots.
    #[wasm_bindgen(js_name = "dropDetachedRoots")]
    pub fn drop_detached_roots(&self, roots: Vec<u32>) -> Vec<u32> {
        if roots.is_empty() {
            return Vec::new();
        }
        let Some(doc_root) = self.resolve_node_id(0) else {
            return Vec::new();
        };
        let mut seen = rustc_hash::FxHashSet::default();
        let mut resolved = Vec::with_capacity(roots.len());
        {
            let handles = self.node_handles.borrow();
            for ext in roots {
                if let Some(id) = handles.resolve(ext) {
                    if id != doc_root && seen.insert(id) {
                        resolved.push((ext, id));
                    }
                }
            }
            drop(handles);
        }
        if resolved.is_empty() {
            return Vec::new();
        }
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        let has_pending_images = doc.pending_images_count() > 0;
        let mut stack = Vec::new();
        let mut to_drop = Vec::with_capacity(resolved.len());
        for (ext, root) in resolved {
            if !is_detached_root(&doc, doc_root, root) {
                continue;
            }
            if has_pending_images {
                let mut pending = false;
                stack.clear();
                stack.push(root);
                while let Some(id) = stack.pop() {
                    if doc.node_has_pending_image(id) {
                        pending = true;
                        break;
                    }
                    push_subtree_children(&doc, id, &mut stack);
                }
                if pending {
                    continue;
                }
            }
            to_drop.push((ext, root));
        }
        if to_drop.is_empty() {
            drop(doc);
            return Vec::new();
        }
        for &(_, root) in &to_drop {
            doc.on_subtree_detached(root);
        }
        let mut node_handles = self.node_handles.borrow_mut();
        let mut template_contents = self.template_contents.borrow_mut();
        let mut dropped_roots = Vec::with_capacity(to_drop.len());
        for (ext, root) in to_drop {
            if doc.links(root).is_none() {
                continue;
            }
            let dropped = doc.remove_and_drop_node_with(root, &mut |id| {
                node_handles.retire(id);
                template_contents.remove(&id);
            });
            if dropped {
                dropped_roots.push(ext);
            }
        }
        drop(template_contents);
        drop(node_handles);
        if !dropped_roots.is_empty() {
            doc.dom.release_scratch();
            self.layout_dirty.set(true);
        }
        drop(doc);
        dropped_roots
    }

    #[wasm_bindgen(js_name = "replaceChildNode")]
    pub fn replace_child_node(&self, new_child_id: u32, old_child_id: u32) -> bool {
        let (Some(new_child_id), Some(old_child_id)) = (
            self.resolve_node_id(new_child_id),
            self.resolve_node_id(old_child_id),
        ) else {
            return false;
        };
        let Some(mut doc) = self.borrow_doc_mut() else {
            return false;
        };
        if doc.links(new_child_id).is_none() || doc.links(old_child_id).is_none() {
            drop(doc);
            return false;
        }
        let parent = doc
            .links(old_child_id)
            .and_then(|links| links.parent)
            .unwrap_or(old_child_id);
        self.replace_child_inner(&mut doc, parent, new_child_id, old_child_id);
        drop(doc);
        true
    }

    /// Replaces `old_child_id` under `parent_id` (or its parent when negative) and packs
    /// `(old_parent_field << 6) | flags` into an exact f64, or a negative code without mutating.
    #[wasm_bindgen(js_name = "replaceChildInParent")]
    pub fn replace_child_in_parent(
        &self,
        parent_id: i32,
        new_child_id: u32,
        old_child_id: u32,
        want_new_content: bool,
        want_old_content: bool,
        check_detached: bool,
    ) -> f64 {
        let (Some(new_child), Some(old_child)) = (
            self.resolve_node_id(new_child_id),
            self.resolve_node_id(old_child_id),
        ) else {
            return REPLACE_FALLBACK;
        };
        let explicit_ext = u32::try_from(parent_id).ok();
        let explicit_parent = match explicit_ext {
            Some(ext) => match self.resolve_node_id(ext) {
                Some(parent) => Some(parent),
                None => return REPLACE_FALLBACK,
            },
            None => None,
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return REPLACE_FALLBACK,
        };
        let Some(new_links) = doc.links(new_child).cloned() else {
            drop(doc);
            return REPLACE_FALLBACK;
        };
        let Some(old_links) = doc.links(old_child).cloned() else {
            drop(doc);
            return REPLACE_FALLBACK;
        };
        let parent = match explicit_parent {
            Some(parent) => {
                if old_links.parent != Some(parent) || !can_have_children(&doc, parent) {
                    drop(doc);
                    return REPLACE_FALLBACK;
                }
                parent
            }
            None => {
                let Some(parent) = old_links.parent else {
                    drop(doc);
                    return REPLACE_NO_PARENT;
                };
                let is_plain_element = doc
                    .element(parent)
                    .is_some_and(|el| !(el.ns().is_html() && &**doc.tag_name(el) == "template"));
                let under_root =
                    doc.links(parent).and_then(|links| links.parent) == Some(doc.root());
                if !is_plain_element || under_root {
                    drop(doc);
                    return REPLACE_FALLBACK;
                }
                parent
            }
        };
        if matches!(new_links.kind, NodeKind::Document | NodeKind::ShadowRoot) {
            drop(doc);
            return REPLACE_FALLBACK;
        }
        let is_leaf = new_links.first_child().is_none()
            && doc.attached_shadow_root_id(new_child).is_none()
            && doc.template_contents(new_child).is_none()
            && self.template_contents.borrow().get(&new_child).is_none();
        let is_self_replace = new_child == old_child;
        if parent == new_child || (!is_leaf && is_inclusive_ancestor_node(&doc, new_child, parent))
        {
            drop(doc);
            return REPLACE_FALLBACK;
        }
        let old_content = if want_old_content {
            crate::dom::tree::subtree_content_of(&doc, old_child, false)
        } else {
            0
        };
        if !is_self_replace
            && want_old_content
            && (old_content & crate::dom::tree::HAS_RESOURCES) != 0
        {
            drop(doc);
            return REPLACE_FALLBACK;
        }
        let old_parent = new_links.parent;
        let was_moved = old_parent.is_some();
        let in_detached_parent =
            check_detached && old_parent.is_some_and(|old| !doc.is_in_document(old));
        let old_in_detached_parent =
            !is_self_replace && check_detached && !doc.is_in_document(parent);
        self.replace_child_inner(&mut doc, parent, new_child, old_child);
        let new_content = if want_new_content {
            crate::dom::tree::subtree_content_of(&doc, new_child, !was_moved)
        } else {
            0
        };
        drop(doc);
        let mut flags = new_content;
        if was_moved {
            flags |= INSERT_FLAG_WAS_MOVED;
        }
        if in_detached_parent {
            flags |= INSERT_FLAG_IN_DETACHED_PARENT;
        }
        if !is_self_replace && (old_content & 1) != 0 {
            flags |= REPLACE_FLAG_OLD_HAS_NAMES;
        }
        if old_in_detached_parent {
            flags |= REPLACE_FLAG_OLD_IN_DETACHED_PARENT;
        }
        let old_parent_field: u64 = match (old_parent, explicit_ext) {
            (None, _) => 0,
            (Some(old), None) if old == parent => 0,
            (Some(old), Some(ext)) if old == parent => u64::from(ext) + 1,
            (Some(old), _) => u64::from(self.external_node_id(old)) + 1,
        };
        ((old_parent_field << 6) | u64::from(flags)) as f64
    }

    #[wasm_bindgen(js_name = "setNodeText")]
    pub fn set_node_text(&self, node_id: u32, text: &str) -> bool {
        self.set_node_text_inner(node_id, text)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn set_node_text_inner(&self, node_id: u32, text: &str) -> bool {
        let Some((nid, mut doc)) = self.write_node(node_id) else {
            return false;
        };

        let Some(kind) = doc.links(nid).map(|links| links.kind) else {
            return false;
        };
        if kind == NodeKind::Text {
            doc.set_text(nid, text);
            doc.dom.release_scratch();
            self.layout_dirty.set(true);
            return true;
        }

        while let Some(child) = doc.links(nid).and_then(|links| links.first_child()) {
            doc.remove_node(child);
        }
        if !text.is_empty() && can_have_children(&doc, nid) {
            let tid = doc.create_text(text);
            doc.append_child(nid, tid);
        }
        doc.dom.release_scratch();
        self.forget_dropped_templates(&doc);
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "appendNodeText")]
    pub fn append_node_text(&self, node_id: u32, text: &str) -> bool {
        let Some((nid, mut doc)) = self.write_node(node_id) else {
            return false;
        };
        // A text node that `set_node_text` dropped keeps its handle, so resolve
        // can still return an id that the tree no longer holds; check before mutate.
        if doc.links(nid).is_none() {
            return false;
        }
        let ok = doc.append_text_in_place(nid, text);
        if ok {
            doc.dom.release_scratch();
            self.layout_dirty.set(true);
        }
        ok
    }

    #[wasm_bindgen(js_name = "styleTextEpoch")]
    pub fn style_text_epoch(&self) -> u32 {
        self.doc
            .try_borrow()
            .map(|doc| doc.style_text_epoch())
            .unwrap_or(0)
    }
}

impl DomHandle {
    fn replace_child_inner(
        &self,
        doc: &mut WaveDoc,
        parent: NodeId,
        new_child: NodeId,
        old_child: NodeId,
    ) {
        if new_child == old_child {
            self.layout_dirty.set(true);
        } else {
            self.link_child_inner(doc, parent, new_child, Some(old_child));
            self.detach_node_inner(doc, old_child);
        }
    }

    fn link_child_inner(
        &self,
        doc: &mut WaveDoc,
        parent: NodeId,
        child: NodeId,
        effective_ref: Option<NodeId>,
    ) {
        match effective_ref {
            None => {
                doc.append_child(parent, child);
            }
            Some(ref_node) => {
                doc.insert_before(ref_node, child);
            }
        }
        self.layout_dirty.set(true);
    }

    fn detach_node_inner(&self, doc: &mut WaveDoc, node: NodeId) {
        let is_style = doc
            .element(node)
            .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "style");
        doc.detach_node(node);
        if is_style {
            doc.dom.release_scratch();
        }
        self.layout_dirty.set(true);
    }

    // Dropping an element's children for its text reports none of the nodes, so a template among
    // them leaves its entry behind; drop the entries whose template or content no longer exists.
    fn forget_dropped_templates(&self, doc: &Document) {
        let mut template_contents = self.template_contents.borrow_mut();
        if !template_contents.is_empty() {
            template_contents.retain(|&template, &mut contents| {
                doc.links(template).is_some() && doc.links(contents).is_some()
            });
        }
    }
}

#[cfg(test)]
impl DomHandle {
    pub fn get_comment_data(&self, node_id: u32) -> String {
        let Some((internal_id, doc)) = self.read_node(node_id) else {
            return String::new();
        };
        if !doc
            .links(internal_id)
            .is_some_and(|links| links.kind == NodeKind::Comment)
        {
            return String::new();
        }
        doc.text(internal_id).unwrap_or_default().to_owned()
    }
}

/// Copy every attribute of `from_id` onto the freshly created `to_id` with its namespace.
fn copy_attributes(from: &Document, to: &mut Document, from_id: NodeId, to_id: NodeId) {
    let Some(source) = from.element(from_id) else {
        return;
    };
    let pool = from.attr_pool();
    let attrs = pool.attrs(source);
    for (index, attr) in attrs.iter().enumerate() {
        let value = from.strings().get(attr.value);
        let prefix = from.attr_prefix(from_id, index).cloned();
        let local = pool.names.name(attr.name).clone();
        if attr.name.ns() == NamespaceId::Custom {
            let slot = source.attr_start.saturating_add(index as u32);
            let custom = pool.custom_attr_ns(slot).cloned();
            to.set_attr_with_custom_ns(
                to_id,
                local,
                attr.name.ns(),
                prefix,
                custom.as_ref(),
                value,
            );
        } else {
            to.set_attr(to_id, local, attr.name.ns(), prefix, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::query_selector_id;

    #[test]
    fn set_attribute_unchanged_skips_layout_dirty_and_svg_change() {
        let dom = DomHandle::new(
            "<!doctype html><svg><rect id='r' width='10'/></svg>",
            "https://test.example/",
        );
        dom.resolve_layout();
        dom.layout_dirty.set(false);
        let rect = query_selector_id(&dom, "#r");
        assert!(dom.set_attribute(rect, "width", "10"));
        assert!(!dom.layout_dirty.get());
        assert!(dom.set_attribute(rect, "width", "20"));
        assert!(dom.layout_dirty.get());
    }
}
