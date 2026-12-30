// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CDP node descriptions and the not-rendered node scan.

use serde::Serialize;
use wasm_bindgen::prelude::*;
use wave_dom::element::{ElementData, NamespaceId, ShadowRootMode};
use wave_dom::{Document, NodeKind};

use crate::{DomHandle, LayoutMode, NodeHandleMap, NodeId};

/// DFS walk collecting descendant ids (excluding `start`). Allocates
/// the output Vec once at the call site.
/// Wire shape for `notRenderedNodeIds`. Two lists, not one: see the
/// method doc for why display:none and visibility must stay apart.
#[derive(Default, serde::Serialize)]
pub(crate) struct NotRenderedIds {
    #[serde(rename = "displayNone")]
    pub(crate) display_none: Vec<u32>,
    pub(crate) invisible: Vec<u32>,
}

struct VisibilityCursor {
    id: NodeId,
    next_child: Option<NodeId>,
    shadow_pending: bool,
}

impl VisibilityCursor {
    fn new(doc: &Document, id: NodeId) -> Self {
        Self {
            id,
            next_child: doc.last_child(id),
            shadow_pending: true,
        }
    }
}

fn next_visibility_node(doc: &Document, stack: &mut Vec<VisibilityCursor>) -> Option<NodeId> {
    loop {
        let cursor = stack.last_mut()?;
        if doc.links(cursor.id).is_none() {
            stack.pop();
            continue;
        }
        if let Some(child) = cursor.next_child {
            cursor.next_child = doc.prev_sibling(child);
            return Some(child);
        }
        if cursor.shadow_pending {
            cursor.shadow_pending = false;
            if let Some(shadow) = doc.attached_shadow_root_id(cursor.id) {
                return Some(shadow);
            }
        }
        stack.pop();
    }
}

// The TypeScript shape of a serialized CdpNode (nodeInfo, getDocument, nodeSubtree) and
// AttributeList (attributeList). serde_wasm_bindgen writes a skipped or None field as absent
// or undefined, hence the optional members. Keep it in step with CdpNode, AttributeList and
// CdpAttributeNamespace.
#[wasm_bindgen(typescript_custom_section)]
const TS_CDP_NODE: &str = r#"
export interface KsAttributeNamespace {
    qualifiedName: string;
    namespaceURI: string;
    prefix?: string;
    localName: string;
}
export interface KsNodeIdentity {
    nodeType: number;
    nodeName: string;
    localName: string;
    nodeValue: string;
    namespaceURI?: string;
}
export interface KsAttributeList {
    attributes?: string[];
    attributeNamespaces?: KsAttributeNamespace[];
}
export interface KsNodeInfo extends KsNodeIdentity {
    nodeId: number;
    backendNodeId: number;
    childNodeCount: number;
    attributes?: string[];
    attributeNamespaces?: KsAttributeNamespace[];
    documentURL?: string;
    baseURL?: string;
    xmlVersion?: string;
    children?: KsNodeInfo[];
    shadowRoots?: KsNodeInfo[];
    shadowRootType?: "open" | "closed";
}
export interface KsSubtreeBudgetError {
    nodes: number;
    /** Lower bound that already exceeds budget. */
    atLeastBytes: number;
    nodesAtLeast: boolean;
    budget: number;
}
export interface KsStartupScan {
    namedIds: string;
    shadowTemplates: number[];
    svgUses: number[];
    preloadLinks: number[];
    sizedSelects?: number[];
    iframes: number[];
    scripts: number[];
}
"#;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NodeIdentity {
    pub(crate) node_type: u32,
    pub(crate) node_name: String,
    pub(crate) local_name: String,
    pub(crate) node_value: String,
    #[serde(rename = "namespaceURI", skip_serializing_if = "Option::is_none")]
    pub(crate) namespace_uri: Option<String>,
}

// DOM `Node.nodeType` values, which CDP reports verbatim.
const ELEMENT_NODE: u32 = 1;
const TEXT_NODE: u32 = 3;
const PROCESSING_INSTRUCTION_NODE: u32 = 7;
const COMMENT_NODE: u32 = 8;
const DOCUMENT_NODE: u32 = 9;
const DOCUMENT_TYPE_NODE: u32 = 10;
const DOCUMENT_FRAGMENT_NODE: u32 = 11;

impl NodeIdentity {
    fn new(node_type: u32, node_name: &str, node_value: impl Into<String>) -> Self {
        Self {
            node_type,
            node_name: node_name.to_string(),
            local_name: String::new(),
            node_value: node_value.into(),
            namespace_uri: None,
        }
    }

    /// An element's identity. CDP uppercases the name in the HTML namespace.
    fn element(doc: &Document, data: &ElementData, namespace_uri: Option<String>) -> Self {
        let local = doc.tag_name(data).to_string();
        let qualified = match data.prefix() {
            Some(prefix) => format!("{prefix}:{local}"),
            None => local.clone(),
        };
        let node_name = if data.ns() == NamespaceId::Html {
            qualified.to_ascii_uppercase()
        } else {
            qualified
        };
        Self {
            node_type: ELEMENT_NODE,
            node_name,
            local_name: local,
            node_value: String::new(),
            namespace_uri,
        }
    }
}

fn namespace_uri_for(ns: NamespaceId) -> Option<&'static str> {
    match ns {
        NamespaceId::None | NamespaceId::Custom => None,
        NamespaceId::Html => Some("http://www.w3.org/1999/xhtml"),
        NamespaceId::Svg => Some("http://www.w3.org/2000/svg"),
        NamespaceId::MathMl => Some("http://www.w3.org/1998/Math/MathML"),
        NamespaceId::XLink => Some("http://www.w3.org/1999/xlink"),
        NamespaceId::Xml => Some("http://www.w3.org/XML/1998/namespace"),
        NamespaceId::Xmlns => Some("http://www.w3.org/2000/xmlns/"),
    }
}

/// The namespace URI CDP reports for an element, and only for one outside the HTML namespace.
fn element_namespace_uri(data: &ElementData) -> Option<String> {
    match data.ns() {
        NamespaceId::Html | NamespaceId::None => None,
        NamespaceId::Custom => data
            .custom_namespace()
            .filter(|ns| !ns.is_empty())
            .map(ToString::to_string),
        other => namespace_uri_for(other).map(str::to_string),
    }
}

fn attr_namespace_uri(
    doc: &Document,
    node: NodeId,
    index: usize,
    ns: NamespaceId,
) -> Option<String> {
    match ns {
        NamespaceId::None => None,
        NamespaceId::Custom => {
            let slot = doc
                .element(node)?
                .attr_start
                .checked_add(u32::try_from(index).ok()?)?;
            doc.attr_pool()
                .custom_attr_ns(slot)
                .filter(|ns| !ns.is_empty())
                .map(ToString::to_string)
        }
        other => namespace_uri_for(other).map(str::to_string),
    }
}

pub(crate) fn describe_node_identity(doc: &Document, id: NodeId) -> Option<NodeIdentity> {
    let kind = doc.links(id)?.kind;
    Some(match kind {
        NodeKind::Document => NodeIdentity::new(DOCUMENT_NODE, "#document", ""),
        NodeKind::ShadowRoot => NodeIdentity::new(DOCUMENT_FRAGMENT_NODE, "#document-fragment", ""),
        NodeKind::Comment => NodeIdentity::new(
            COMMENT_NODE,
            "#comment",
            doc.text(id).unwrap_or("").to_string(),
        ),
        NodeKind::Text => {
            NodeIdentity::new(TEXT_NODE, "#text", doc.text(id).unwrap_or("").to_string())
        }
        NodeKind::Element => {
            let data = doc.element(id)?;
            NodeIdentity::element(doc, data, element_namespace_uri(data))
        }
        NodeKind::DocumentType => {
            let name = doc.doctype_info(id).map_or("", |d| d.name.as_str());
            NodeIdentity::new(DOCUMENT_TYPE_NODE, name, "")
        }
        NodeKind::ProcessingInstruction => {
            let pi = doc.pi_info(id)?;
            NodeIdentity::new(PROCESSING_INSTRUCTION_NODE, &pi.target, pi.data.clone())
        }
    })
}

pub(crate) const NODE_IDENTITY_FALLBACK: i32 = 0;
pub(crate) const NODE_IDENTITY_MISSING: i32 = -1;
pub(crate) const NODE_IDENTITY_BUSY: i32 = -2;
pub(crate) const NODE_IDENTITY_TEXT: i32 = -3;
pub(crate) const NODE_IDENTITY_SHADOW_ROOT: i32 = -4;
pub(crate) const NODE_IDENTITY_DOCUMENT: i32 = -5;

// Sorted HTML tags matching dom-shim resolve.ts; binary_search keeps one source of truth.
pub(crate) const KNOWN_HTML_TAGS: &[&str] = &[
    "a",
    "abbr",
    "acronym",
    "address",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "basefont",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "font",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "link",
    "listing",
    "main",
    "map",
    "mark",
    "marquee",
    "menu",
    "meta",
    "meter",
    "nav",
    "nobr",
    "noembed",
    "noframes",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "param",
    "picture",
    "plaintext",
    "pre",
    "progress",
    "q",
    "rb",
    "rp",
    "rt",
    "rtc",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "slot",
    "small",
    "source",
    "span",
    "strike",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "tt",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
    "xmp",
];

// Sorted SVG tags matching dom-shim svg.ts; codes immediately follow KNOWN_HTML_TAGS.
pub(crate) const KNOWN_SVG_TAGS: &[&str] = &[
    "a",
    "circle",
    "clipPath",
    "defs",
    "desc",
    "ellipse",
    "foreignObject",
    "g",
    "image",
    "line",
    "linearGradient",
    "marker",
    "mask",
    "path",
    "pattern",
    "polygon",
    "polyline",
    "radialGradient",
    "rect",
    "script",
    "stop",
    "style",
    "svg",
    "switch",
    "symbol",
    "text",
    "textPath",
    "title",
    "tspan",
    "use",
    "view",
];

pub(crate) fn identity_tag_table() -> String {
    format!("{}|{}", KNOWN_HTML_TAGS.join(","), KNOWN_SVG_TAGS.join(","))
}

fn element_identity_code(doc: &Document, data: &ElementData) -> i32 {
    if data.prefix().is_some() {
        return NODE_IDENTITY_FALLBACK;
    }
    let local: &str = doc.tag_name(data);
    match data.ns() {
        NamespaceId::Html => KNOWN_HTML_TAGS
            .binary_search(&local)
            .map_or(NODE_IDENTITY_FALLBACK, |idx| (idx + 1) as i32),
        NamespaceId::Svg => KNOWN_SVG_TAGS
            .binary_search(&local)
            .map_or(NODE_IDENTITY_FALLBACK, |idx| {
                (KNOWN_HTML_TAGS.len() + idx + 1) as i32
            }),
        _ => NODE_IDENTITY_FALLBACK,
    }
}

pub(crate) fn describe_node_identity_code(doc: &Document, id: NodeId) -> Option<i32> {
    let kind = doc.links(id)?.kind;
    Some(match kind {
        NodeKind::Document => NODE_IDENTITY_DOCUMENT,
        NodeKind::ShadowRoot => NODE_IDENTITY_SHADOW_ROOT,
        NodeKind::Text => NODE_IDENTITY_TEXT,
        NodeKind::Element => element_identity_code(doc, doc.element(id)?),
        NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {
            NODE_IDENTITY_FALLBACK
        }
    })
}

#[derive(Serialize)]
pub(crate) struct CdpNode {
    #[serde(rename = "nodeId")]
    node_id: u32,
    #[serde(rename = "backendNodeId")]
    backend_node_id: u32,
    #[serde(rename = "nodeType")]
    node_type: u32,
    #[serde(rename = "nodeName")]
    node_name: String,
    #[serde(rename = "localName")]
    local_name: String,
    #[serde(rename = "nodeValue")]
    node_value: String,
    #[serde(rename = "childNodeCount")]
    child_node_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    attributes: Option<Vec<String>>,
    #[serde(
        rename = "attributeNamespaces",
        skip_serializing_if = "Option::is_none"
    )]
    attribute_namespaces: Option<Vec<CdpAttributeNamespace>>,
    #[serde(rename = "documentURL", skip_serializing_if = "Option::is_none")]
    document_url: Option<String>,
    #[serde(rename = "baseURL", skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    #[serde(rename = "xmlVersion", skip_serializing_if = "Option::is_none")]
    xml_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    children: Option<Vec<CdpNode>>,
    #[serde(rename = "shadowRoots", skip_serializing_if = "Option::is_none")]
    shadow_roots: Option<Vec<CdpNode>>,
    #[serde(rename = "shadowRootType", skip_serializing_if = "Option::is_none")]
    shadow_root_type: Option<String>,
    #[serde(rename = "namespaceURI", skip_serializing_if = "Option::is_none")]
    namespace_uri: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct CdpAttributeNamespace {
    #[serde(rename = "qualifiedName")]
    qualified_name: String,
    #[serde(rename = "namespaceURI")]
    namespace_uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    prefix: Option<String>,
    #[serde(rename = "localName")]
    local_name: String,
}

/// How much of a node's subtree a description includes, as CDP's `depth` and `pierce`.
#[derive(Clone, Copy)]
pub(crate) struct Subtree {
    /// Levels of children to include; negative includes the whole subtree.
    pub(crate) depth: i32,
    /// Whether shadow roots are described to `depth`, rather than without their children.
    pub(crate) pierce: bool,
}

impl Subtree {
    fn below(self) -> Subtree {
        Subtree {
            depth: if self.depth > 0 {
                self.depth - 1
            } else {
                self.depth
            },
            ..self
        }
    }
}

// JSRPC accepts 33,554,432 serialized bytes and rejects 33,554,433. Reserve 4 KiB for the
// envelope and differences in serialization.
pub(crate) const SUBTREE_BUDGET_BYTES: usize = 32 * 1024 * 1024 - 4 * 1024;

pub(crate) struct SubtreeSize {
    pub(crate) nodes: usize,
    pub(crate) at_least_bytes: usize,
    pub(crate) nodes_at_least: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubtreeBudgetError {
    pub(crate) nodes: usize,
    /// Lower bound that already exceeds budget.
    pub(crate) at_least_bytes: usize,
    pub(crate) nodes_at_least: bool,
    pub(crate) budget: usize,
}

// V8's ValueSerializer writes tags, varint lengths and UTF-16 padding:
// https://github.com/v8/v8/blob/main/src/objects/value-serializer.cc
fn varint_size(mut value: usize) -> usize {
    let mut bytes = 1;
    while value >= 128 {
        value >>= 7;
        bytes += 1;
    }
    bytes
}

fn string_size(parts: &[&str]) -> usize {
    let mut units = 0usize;
    let mut latin1 = true;
    for ch in parts.iter().flat_map(|part| part.chars()) {
        units = units.saturating_add(ch.len_utf16());
        latin1 &= ch <= '\u{ff}';
    }
    let bytes = units.saturating_mul(if latin1 { 1 } else { 2 });
    1usize
        .saturating_add(varint_size(bytes))
        .saturating_add(bytes)
        .saturating_add(usize::from(!latin1))
}

fn integer_size(value: u32) -> usize {
    if value >= (1 << 30) {
        9 // A V8 heap number, on builds with 31-bit Smis.
    } else {
        1 + varint_size((value as usize) * 2)
    }
}

fn array_size(length: usize) -> usize {
    3 + 2 * varint_size(length)
}

fn property_size(name: &str) -> usize {
    2 + name.len()
}

/// One node the walk visits, with its depth in light children and the number of shadow roots
/// above it that hide their children from the walk.
#[derive(Clone, Copy)]
struct WalkStep {
    id: NodeId,
    light_depth: usize,
    opaque_shadows: usize,
}

/// One open node in the walk, with the children it has not visited yet.
struct WalkFrame {
    step: WalkStep,
    next_child: Option<NodeId>,
    include_children: bool,
    shadow_pending: bool,
}

/// What one node's description includes, as `describe_node` decides it.
#[derive(Clone, Copy)]
struct NodeScope {
    include_children: bool,
    child_count: Option<usize>,
    has_shadow: bool,
}

impl NodeScope {
    fn of(doc: &Document, id: NodeId, subtree: Subtree, step: WalkStep) -> Self {
        let at_limit = step.opaque_shadows > 0
            || (subtree.depth >= 0 && step.light_depth >= subtree.depth as usize);
        let has_shadow_root = doc.attached_shadow_root_id(id).is_some();
        let include_children = !at_limit || has_shadow_root || lone_text_child(doc, id).is_some();
        let child_count = if !at_limit || has_shadow_root {
            Some(live_child_count(doc, id))
        } else if include_children {
            Some(1)
        } else {
            None
        };
        Self {
            include_children,
            child_count,
            has_shadow: live_shadow_root(doc, id).is_some(),
        }
    }

    /// Only the node's own record, without the children or shadow root it describes.
    fn without_children(self) -> Self {
        Self {
            include_children: false,
            child_count: None,
            has_shadow: false,
        }
    }
}

// The stack holds one frame per depth, not per node. Child indices stay valid across
// nested visits, independent of the shared sibling-index hint.
fn walk_subtree(
    doc: &Document,
    root: NodeId,
    subtree: Subtree,
    mut visit: impl FnMut(NodeId, NodeScope) -> bool,
) {
    let mut stack: Vec<WalkFrame> = Vec::new();
    let mut pending = Some(WalkStep {
        id: root,
        light_depth: 0,
        opaque_shadows: 0,
    });
    while let Some(step) = pending.take().or_else(|| descend(doc, &mut stack, subtree)) {
        if doc.links(step.id).is_none() {
            continue;
        }
        let scope = NodeScope::of(doc, step.id, subtree, step);
        if !visit(step.id, scope) {
            return;
        }
        stack.push(WalkFrame {
            step,
            next_child: doc.links(step.id).and_then(|links| links.first_child()),
            include_children: scope.include_children,
            shadow_pending: true,
        });
    }
}

/// The next node to visit once the stack's open nodes are exhausted, or None at the end.
fn descend(doc: &Document, stack: &mut Vec<WalkFrame>, subtree: Subtree) -> Option<WalkStep> {
    loop {
        let frame = stack.last_mut()?;
        if doc.links(frame.step.id).is_none() {
            stack.pop();
            continue;
        }
        if frame.include_children {
            let step = frame.step;
            while let Some(child) = frame.next_child {
                frame.next_child = doc.links(child).and_then(|links| links.next_sibling);
                if doc.links(child).is_some() && !is_document_doctype_child(doc, step.id, child) {
                    return Some(WalkStep {
                        id: child,
                        light_depth: step.light_depth + 1,
                        ..step
                    });
                }
            }
        }
        if frame.shadow_pending {
            frame.shadow_pending = false;
            if let Some(shadow) = live_shadow_root(doc, frame.step.id) {
                return Some(WalkStep {
                    id: shadow,
                    light_depth: frame.step.light_depth,
                    opaque_shadows: frame.step.opaque_shadows + usize::from(!subtree.pierce),
                });
            }
        }
        stack.pop();
    }
}

fn is_document_doctype_child(doc: &Document, parent: NodeId, child: NodeId) -> bool {
    doc.links(parent)
        .is_some_and(|links| links.kind == NodeKind::Document)
        && doc
            .links(child)
            .is_some_and(|links| links.kind == NodeKind::DocumentType)
}

fn live_shadow_root(doc: &Document, id: NodeId) -> Option<NodeId> {
    doc.attached_shadow_root_id(id)
        .filter(|&shadow| doc.links(shadow).is_some())
}

fn live_child_count(doc: &Document, id: NodeId) -> usize {
    let mut count = 0;
    let mut child = doc.links(id).and_then(|links| links.first_child());
    while let Some(child_id) = child {
        child = doc.links(child_id).and_then(|links| links.next_sibling);
        if doc.links(child_id).is_some() && !is_document_doctype_child(doc, id, child_id) {
            count += 1;
        }
    }
    count
}

/// The node's only child, when it is a text node.
fn lone_text_child(doc: &Document, id: NodeId) -> Option<NodeId> {
    let only = doc.links(id)?.first_child()?;
    if doc.links(only)?.next_sibling.is_some() {
        return None;
    }
    doc.links(only)
        .is_some_and(|links| links.kind == NodeKind::Text)
        .then_some(only)
}

pub(crate) fn subtree_size(
    doc: &Document,
    root: NodeId,
    base_url: &str,
    subtree: Subtree,
    handles: &NodeHandleMap,
) -> SubtreeSize {
    subtree_size_impl(doc, root, base_url, subtree, handles, false)
}

fn subtree_size_impl(
    doc: &Document,
    root: NodeId,
    base_url: &str,
    subtree: Subtree,
    handles: &NodeHandleMap,
    single_node: bool,
) -> SubtreeSize {
    let mut size = SubtreeSize {
        nodes: 0,
        at_least_bytes: 2,
        nodes_at_least: false,
    };
    // Every serialized node has seven property names and values, exceeding 70 bytes.
    walk_subtree(doc, root, subtree, |_, _| {
        size.nodes = size.nodes.saturating_add(1);
        !single_node && size.nodes.saturating_mul(70) <= SUBTREE_BUDGET_BYTES
    });
    if size.nodes.saturating_mul(70) > SUBTREE_BUDGET_BYTES {
        size.at_least_bytes = size.nodes.saturating_mul(70);
        size.nodes_at_least = true;
        return size;
    }
    // Unassigned handles are issued while describing; bound each by the last possible ID.
    let max_new_id = handles.max_new_external(u32::try_from(size.nodes).unwrap_or(u32::MAX));
    walk_subtree(doc, root, subtree, |node, scope| {
        let scope = if single_node {
            scope.without_children()
        } else {
            scope
        };
        let id = handles.existing_external(node).unwrap_or(max_new_id);
        let bytes = node_bytes(doc, node, base_url, id, scope);
        size.at_least_bytes = size.at_least_bytes.saturating_add(bytes);
        !single_node && size.at_least_bytes <= SUBTREE_BUDGET_BYTES
    });
    size
}

/// A lower bound on the bytes V8 serializes for one described node, without its descendants.
fn node_bytes(doc: &Document, node: NodeId, base_url: &str, id: u32, scope: NodeScope) -> usize {
    let mut bytes = 3
        + property_size("nodeId")
        + integer_size(id)
        + property_size("backendNodeId")
        + integer_size(id)
        + property_size("nodeType")
        + 2
        + property_size("nodeName")
        + property_size("localName")
        + property_size("nodeValue")
        + property_size("childNodeCount")
        + integer_size(doc.child_count(node) as u32);
    let Some(kind) = doc.links(node).map(|links| links.kind) else {
        return bytes;
    };
    match kind {
        NodeKind::Document => {
            bytes = bytes
                .saturating_add(string_size(&["#document"]))
                .saturating_add(string_size(&[""]) * 2)
                .saturating_add(property_size("documentURL"))
                .saturating_add(string_size(&[base_url]))
                .saturating_add(property_size("baseURL"))
                .saturating_add(string_size(&[base_url]))
                .saturating_add(property_size("xmlVersion"))
                .saturating_add(string_size(&[""]));
        }
        NodeKind::ShadowRoot => {
            let mode = doc
                .shadow_root_data(node)
                .map_or(ShadowRootMode::Open, |data| data.mode);
            bytes = bytes
                .saturating_add(string_size(&["#document-fragment"]))
                .saturating_add(string_size(&[""]) * 2)
                .saturating_add(property_size("shadowRootType"))
                .saturating_add(string_size(&[match mode {
                    ShadowRootMode::Open => "open",
                    ShadowRootMode::Closed => "closed",
                }]));
        }
        NodeKind::Text => {
            let content = doc.text(node).unwrap_or("");
            bytes = bytes
                .saturating_add(string_size(&["#text"]))
                .saturating_add(string_size(&[""]))
                .saturating_add(string_size(&[content]));
        }
        NodeKind::Comment => {
            let content = doc.text(node).unwrap_or("");
            bytes = bytes
                .saturating_add(string_size(&["#comment"]))
                .saturating_add(string_size(&[""]))
                .saturating_add(string_size(&[content]));
        }
        NodeKind::Element => {
            if let Some(data) = doc.element(node) {
                bytes = bytes.saturating_add(element_bytes(doc, node, data, true));
            }
        }
        NodeKind::DocumentType => {
            let name = doc.doctype_info(node).map_or("", |d| d.name.as_str());
            bytes = bytes
                .saturating_add(string_size(&[name]))
                .saturating_add(string_size(&[""]))
                .saturating_add(string_size(&[""]));
        }
        NodeKind::ProcessingInstruction => {
            let (target, data) = doc
                .pi_info(node)
                .map_or(("", ""), |pi| (pi.target.as_str(), pi.data.as_str()));
            bytes = bytes
                .saturating_add(string_size(&[target]))
                .saturating_add(string_size(&[""]))
                .saturating_add(string_size(&[data]));
        }
    }
    if let Some(length) = scope.child_count {
        bytes = bytes.saturating_add(property_size("children") + array_size(length));
    }
    if scope.has_shadow {
        bytes = bytes.saturating_add(property_size("shadowRoots") + array_size(1));
    }
    bytes
}

/// A lower bound on the bytes of an element record.
fn element_bytes(
    doc: &Document,
    node: NodeId,
    data: &ElementData,
    report_namespace: bool,
) -> usize {
    let local = &**doc.tag_name(data);
    let mut bytes = string_size(&qualified_name_parts(
        data.prefix().map(|p| p.as_ref()),
        local,
    ))
    .saturating_add(string_size(&[local]))
    .saturating_add(string_size(&[""]));
    if report_namespace {
        if let Some(uri) = element_namespace_uri(data) {
            bytes = bytes
                .saturating_add(property_size("namespaceURI"))
                .saturating_add(string_size(&[&uri]));
        }
    }
    bytes.saturating_add(attributes_bytes(doc, node, data.attrs(doc.attr_pool())))
}

/// A lower bound on the bytes of an element's `attributes` and `attributeNamespaces` records.
fn attributes_bytes(doc: &Document, node: NodeId, attrs: &[wave_dom::AttrEntry]) -> usize {
    if attrs.is_empty() {
        return 0;
    }
    let pool = doc.attr_pool();
    let mut bytes =
        property_size("attributes").saturating_add(array_size(attrs.len().saturating_mul(2)));
    for (index, attr) in attrs.iter().enumerate() {
        let prefix = doc.attr_prefix(node, index).map(|p| p.as_ref());
        bytes = bytes
            .saturating_add(qualified_name_size(
                prefix,
                pool.names.name(attr.name).as_ref(),
            ))
            .saturating_add(string_size(&[doc.strings().get(attr.value)]));
    }
    let namespaced = attrs
        .iter()
        .enumerate()
        .filter(|(index, attr)| attr_namespace_uri(doc, node, *index, attr.name.ns()).is_some())
        .count();
    if namespaced == 0 {
        return bytes;
    }
    bytes = bytes
        .saturating_add(property_size("attributeNamespaces"))
        .saturating_add(array_size(namespaced))
        .saturating_add(
            (property_size("qualifiedName")
                + property_size("namespaceURI")
                + property_size("prefix")
                + property_size("localName"))
            .saturating_mul(namespaced),
        );
    for (index, attr) in attrs.iter().enumerate() {
        let Some(namespace_uri) = attr_namespace_uri(doc, node, index, attr.name.ns()) else {
            continue;
        };
        let prefix = doc.attr_prefix(node, index).map(|p| p.as_ref());
        let local = pool.names.name(attr.name).as_ref();
        bytes = bytes
            .saturating_add(qualified_name_size(prefix, local))
            .saturating_add(string_size(&[&namespace_uri]))
            .saturating_add(string_size(&[prefix.unwrap_or("")]))
            .saturating_add(string_size(&[local]));
    }
    bytes
}

/// The bytes of an attribute's qualified name.
fn qualified_name_size(prefix: Option<&str>, local: &str) -> usize {
    string_size(&qualified_name_parts(prefix, local))
}

/// The parts of a qualified name, `prefix:local`, without joining them into one string.
fn qualified_name_parts<'a>(prefix: Option<&'a str>, local: &'a str) -> [&'a str; 3] {
    let prefix = prefix.unwrap_or("");
    [prefix, if prefix.is_empty() { "" } else { ":" }, local]
}

pub(crate) fn check_subtree_budget(
    doc: &Document,
    root: NodeId,
    base_url: &str,
    subtree: Subtree,
    handles: &NodeHandleMap,
) -> Option<SubtreeBudgetError> {
    budget_error(subtree_size(doc, root, base_url, subtree, handles))
}

pub(crate) fn check_node_budget(
    doc: &Document,
    root: NodeId,
    base_url: &str,
    handles: &NodeHandleMap,
) -> Option<SubtreeBudgetError> {
    budget_error(subtree_size_impl(
        doc,
        root,
        base_url,
        Subtree {
            depth: 0,
            pierce: false,
        },
        handles,
        true,
    ))
}

fn budget_error(size: SubtreeSize) -> Option<SubtreeBudgetError> {
    if size.at_least_bytes > SUBTREE_BUDGET_BYTES {
        return Some(SubtreeBudgetError {
            nodes: size.nodes,
            at_least_bytes: size.at_least_bytes,
            nodes_at_least: size.nodes_at_least,
            budget: SUBTREE_BUDGET_BYTES,
        });
    }
    None
}

/// A node's attributes as `nodeInfo` reports them: flat qualified-name/value pairs, plus the
/// namespace of each namespaced attribute. Both are absent when empty or for a non-element.
#[derive(Serialize)]
pub(crate) struct AttributeList {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) attributes: Option<Vec<String>>,
    #[serde(
        rename = "attributeNamespaces",
        skip_serializing_if = "Option::is_none"
    )]
    attribute_namespaces: Option<Vec<CdpAttributeNamespace>>,
}

pub(crate) fn describe_attributes(doc: &Document, id: NodeId) -> Option<AttributeList> {
    let kind = doc.links(id)?.kind;
    let empty = AttributeList {
        attributes: None,
        attribute_namespaces: None,
    };
    if kind != NodeKind::Element {
        return Some(empty);
    }
    let data = doc.element(id)?;
    let pool = doc.attr_pool();
    let attrs = data.attrs(pool);
    let mut flat: Vec<String> = Vec::with_capacity(attrs.len() * 2);
    let mut attribute_namespaces = Vec::new();
    for (index, attr) in attrs.iter().enumerate() {
        let local_name = pool.names.name(attr.name).to_string();
        let prefix = doc.attr_prefix(id, index).map(ToString::to_string);
        // A bare xmlns carries an empty prefix, which must not become ":xmlns".
        let qualified_name = match prefix.as_deref() {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}:{local_name}"),
            _ => local_name.clone(),
        };
        flat.push(qualified_name.clone());
        flat.push(doc.strings().get(attr.value).to_string());
        if let Some(namespace_uri) = attr_namespace_uri(doc, id, index, attr.name.ns()) {
            attribute_namespaces.push(CdpAttributeNamespace {
                qualified_name,
                namespace_uri,
                prefix,
                local_name,
            });
        }
    }
    Some(AttributeList {
        attributes: (!flat.is_empty()).then_some(flat),
        attribute_namespaces: (!attribute_namespaces.is_empty()).then_some(attribute_namespaces),
    })
}

/// The depth at which a described subtree stops descending, bounding recursion on deep trees.
const MAX_CDP_SUBTREE_DEPTH: usize = 256;

/// Describes node `id`; `subtree` None leaves out children and shadow roots.
pub(crate) fn describe_node(
    doc: &Document,
    id: NodeId,
    base_url: &str,
    subtree: Option<Subtree>,
    node_handles: &mut NodeHandleMap,
) -> Option<CdpNode> {
    describe_node_at(doc, id, base_url, subtree, node_handles, 0)
}

fn describe_node_at(
    doc: &Document,
    id: NodeId,
    base_url: &str,
    subtree: Option<Subtree>,
    node_handles: &mut NodeHandleMap,
    depth: usize,
) -> Option<CdpNode> {
    let kind = doc.links(id)?.kind;

    let shadow_root_type: Option<String> = if kind == NodeKind::ShadowRoot {
        doc.shadow_root_data(id).map(|data| match data.mode {
            ShadowRootMode::Open => "open".to_string(),
            ShadowRootMode::Closed => "closed".to_string(),
        })
    } else {
        None
    };
    let NodeIdentity {
        node_type,
        node_name,
        local_name,
        node_value,
        namespace_uri,
    } = describe_node_identity(doc, id)?;
    let is_doc = kind == NodeKind::Document;
    let AttributeList {
        attributes,
        attribute_namespaces,
    } = describe_attributes(doc, id).unwrap_or(AttributeList {
        attributes: None,
        attribute_namespaces: None,
    });

    let child_node_count = live_child_count(doc, id) as u32;
    let descend = depth < MAX_CDP_SUBTREE_DEPTH;
    let children = descend
        .then(|| subtree.and_then(|s| describe_children(doc, id, base_url, s, node_handles, depth)))
        .flatten();
    let shadow_root = descend
        .then(|| {
            subtree.and_then(|s| describe_shadow_root(doc, id, base_url, s, node_handles, depth))
        })
        .flatten();

    Some(CdpNode {
        node_id: node_handles.external_for(id),
        backend_node_id: node_handles.external_for(id),
        node_type,
        node_name,
        local_name,
        node_value,
        child_node_count,
        attributes,
        attribute_namespaces,
        document_url: if is_doc {
            Some(base_url.to_string())
        } else {
            None
        },
        base_url: if is_doc {
            Some(base_url.to_string())
        } else {
            None
        },
        xml_version: if is_doc { Some(String::new()) } else { None },
        children,
        shadow_roots: shadow_root.map(|root| vec![root]),
        shadow_root_type,
        namespace_uri,
    })
}

/// The children a description includes at `subtree`'s depth. A shadow host's light children are
/// what its shadow root slots in, so they stay with the root even at the depth limit.
fn describe_children(
    doc: &Document,
    node_id: NodeId,
    base_url: &str,
    mut subtree: Subtree,
    node_handles: &mut NodeHandleMap,
    depth: usize,
) -> Option<Vec<CdpNode>> {
    if subtree.depth == 0 {
        if doc.attached_shadow_root_id(node_id).is_none() {
            // A lone text child is cheap and shows the element's content without a round trip.
            let only = lone_text_child(doc, node_id)?;
            return describe_node_at(doc, only, base_url, Some(subtree), node_handles, depth + 1)
                .map(|c| vec![c]);
        }
        subtree.depth = 1;
    }
    let below = subtree.below();
    let children = doc.children(node_id);
    let mut out = Vec::with_capacity(children.len());
    for child in children {
        if is_document_doctype_child(doc, node_id, child) {
            continue;
        }
        if let Some(described) =
            describe_node_at(doc, child, base_url, Some(below), node_handles, depth + 1)
        {
            out.push(described);
        }
    }
    Some(out)
}

/// The shadow root, described to `subtree`'s depth only when piercing.
fn describe_shadow_root(
    doc: &Document,
    node_id: NodeId,
    base_url: &str,
    subtree: Subtree,
    node_handles: &mut NodeHandleMap,
    depth: usize,
) -> Option<CdpNode> {
    let shadow_depth = if subtree.pierce { subtree.depth } else { 0 };
    let shadow = Subtree {
        depth: shadow_depth,
        ..subtree
    };
    let root = doc.attached_shadow_root_id(node_id)?;
    describe_node_at(doc, root, base_url, Some(shadow), node_handles, depth + 1)
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "notRenderedNodeIds")]
    pub fn not_rendered_node_ids(&self) -> Result<JsValue, JsError> {
        crate::json_js::to_js(&self.not_rendered_ids())
    }
}

impl DomHandle {
    pub(crate) fn not_rendered_ids(&self) -> NotRenderedIds {
        if self.layout_mode.get() == LayoutMode::Off {
            return NotRenderedIds::default();
        }
        self.ensure_style();
        let Some(doc) = self.borrow_doc() else {
            return NotRenderedIds::default();
        };
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut out = NotRenderedIds::default();
            let root = doc.root();
            let mut stack = vec![VisibilityCursor::new(&doc, root)];
            while let Some(id) = next_visibility_node(&doc, &mut stack) {
                if doc.links(id).is_none() {
                    continue;
                }
                if self.record_unrendered(&doc, id, &mut out) {
                    stack.push(VisibilityCursor::new(&doc, id));
                }
            }
            out
        }))
        .unwrap_or_default();
        drop(doc);
        out
    }

    /// Records a node the page does not render and returns whether its children still matter.
    fn record_unrendered(&self, doc: &Document, id: NodeId, out: &mut NotRenderedIds) -> bool {
        use sand::computed::{DisplayMode, Visibility};
        if !doc.is_element(id) {
            return true;
        }
        let Some(style) = doc.style_id(id) else {
            return true;
        };
        let styles = doc.styles();
        let pool = &styles.pool;
        let box_ = pool.get(style);
        if box_.display == DisplayMode::None {
            drop(styles);
            out.display_none.push(self.external_node_id(id));
            return false;
        }
        let invisible = pool.paint(box_.paint).visibility != Visibility::Visible;
        drop(styles);
        if crate::dom::content_skip::has_no_box(doc, id)
            || crate::dom::content_skip::is_skipped_by_parent(doc, id)
        {
            out.display_none.push(self.external_node_id(id));
            return false;
        }
        if invisible {
            out.invisible.push(self.external_node_id(id));
        }
        true
    }
}
