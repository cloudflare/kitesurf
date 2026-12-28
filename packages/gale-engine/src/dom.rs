// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The DOM operations both front ends share: Wind's native functions and the exports V8 calls.
use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use wave_dom::element::{FormControlState, NamespaceId};
use wave_dom::{Document, NodeId, NodeKind};

pub struct Dom {
    pub doc: Document,
    /// Element and attribute names by number.
    pub names: Vec<LocalName>,
    pub name_ids: FxHashMap<LocalName, u32>,
    /// Attribute values by number, for the V8 side only.
    pub values: Vec<Box<str>>,
    pub focus: Option<NodeId>,
    /// Nodes of the last `querySelectorAll`.
    pub found: Vec<NodeId>,
    /// Scripts and links that scripts added.
    pub inserted: Vec<NodeId>,
    /// Text handed back to V8.
    pub out: Vec<u8>,
}

static mut DOM: Option<Dom> = None;

/// The module is single-threaded and no caller keeps the reference across another call.
#[inline(always)]
#[allow(static_mut_refs)]
pub fn dom() -> &'static mut Dom {
    unsafe { DOM.as_mut().unwrap_unchecked() }
}

pub fn install(html: &str, css: &str) {
    let mut doc = Document::from_html(html);
    if !css.is_empty() {
        doc.add_author_stylesheet(css);
    }
    let dom = Dom {
        doc,
        names: Vec::new(),
        name_ids: FxHashMap::default(),
        values: Vec::new(),
        focus: None,
        found: Vec::new(),
        inserted: Vec::new(),
        out: Vec::new(),
    };
    unsafe { DOM = Some(dom) };
}

/// Whether the parser gave this attribute a namespace and the markup calls it `name`, like `xmlns`
/// or `xlink:href`.
fn is_named(a: &wave_dom::element::AttrEntry, name: &str) -> bool {
    a.ns != NamespaceId::None && qualified(a) == name
}
pub fn qualified(a: &wave_dom::element::AttrEntry) -> String {
    match a.ns {
        NamespaceId::XLink => format!("xlink:{}", &*a.local),
        NamespaceId::Xml => format!("xml:{}", &*a.local),
        NamespaceId::Xmlns if &*a.local != "xmlns" => format!("xmlns:{}", &*a.local),
        _ => a.local.to_string(),
    }
}
impl Dom {
    pub fn name_id(&mut self, name: LocalName) -> u32 {
        if let Some(&id) = self.name_ids.get(&name) {
            return id;
        }
        let id = self.names.len() as u32;
        self.names.push(name.clone());
        self.name_ids.insert(name, id);
        id
    }
    #[inline]
    pub fn node_type(&self, node: NodeId) -> u32 {
        match self.doc.links(node).map(|l| l.kind) {
            Some(NodeKind::Element) => 1,
            Some(NodeKind::Text) => 3,
            Some(NodeKind::ProcessingInstruction) => 7,
            Some(NodeKind::Comment) => 8,
            Some(NodeKind::Document) => {
                if node == self.doc.root() {
                    9
                } else {
                    11
                }
            }
            Some(NodeKind::DocumentType) => 10,
            _ => 11,
        }
    }
    pub fn element_name(&mut self, node: NodeId) -> Option<u32> {
        let name = self.doc.element(node)?.local_name.clone();
        Some(self.name_id(name))
    }
    pub fn create_element(&mut self, name: u32) -> NodeId {
        let local = self.names[name as usize].clone();
        self.doc.create_element(local, NamespaceId::Html, None)
    }
    /// 0 HTML, 1 SVG, 2 MathML.
    #[inline]
    pub fn ns_of(&self, node: NodeId) -> u32 {
        self.doc.element(node).map_or(0, |el| el.ns as u32)
    }
    pub fn create_ns(&mut self, ns: u32, name: &str) -> NodeId {
        let ns = match ns {
            1 => NamespaceId::Svg,
            2 => NamespaceId::MathMl,
            _ => NamespaceId::Html,
        };
        self.doc.create_element(LocalName::from(name), ns, None)
    }
    pub fn clone_node(&mut self, node: NodeId, deep: bool) -> NodeId {
        let copy = self.doc.deep_clone_node(node);
        if !deep {
            while let Some(child) = self.doc.links(copy).and_then(|l| l.first_child()) {
                self.doc.remove_node(child);
            }
        }
        copy
    }
    /// Text and comment data, or a doctype's name.
    pub fn data(&self, node: NodeId) -> Option<&str> {
        self.doc
            .text(node)
            .or_else(|| self.doc.doctype_info(node).map(|d| &*d.name))
    }
    pub fn insert(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) -> bool {
        if self
            .doc
            .links(child)
            .is_some_and(|l| l.kind == NodeKind::Document)
        {
            if before.is_some_and(|b| self.doc.links(b).is_none_or(|l| l.parent != Some(parent))) {
                return false;
            }
            while let Some(first) = self.doc.links(child).and_then(|l| l.first_child()) {
                self.doc.detach_node(first);
                if !self.insert(parent, first, before) {
                    return false;
                }
            }
            return true;
        }
        if self.doc.element(child).is_some_and(|el| {
            el.local_name == markup5ever::local_name!("script")
                || el.local_name == markup5ever::local_name!("link")
        }) {
            self.inserted.push(child);
        }
        match before {
            None => self.doc.append_child(parent, child),
            Some(before) => {
                self.doc
                    .links(before)
                    .is_some_and(|l| l.parent == Some(parent))
                    && self.doc.insert_before(before, child)
            }
        }
    }
    pub fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if self
            .doc
            .links(child)
            .is_none_or(|l| l.parent != Some(parent))
        {
            return false;
        }
        self.doc.detach_node(child);
        true
    }
    pub fn set_text_content(&mut self, node: NodeId, text: &str) {
        if self.doc.is_text_node(node) {
            self.doc.set_text(node, text);
            return;
        }
        while let Some(child) = self.doc.links(node).and_then(|l| l.first_child()) {
            self.doc.detach_node(child);
        }
        if !text.is_empty() {
            let child = self.doc.create_text(text);
            self.doc.append_child(node, child);
        }
    }
    #[inline]
    pub fn set_attr(&mut self, node: NodeId, name: u32, value: &str) {
        let local = self.names[name as usize].clone();
        self.doc
            .set_attr(node, local, NamespaceId::None, None, value);
    }
    #[inline]
    pub fn remove_attr(&mut self, node: NodeId, name: u32) {
        let local = &self.names[name as usize];
        self.doc.remove_attr(node, local, NamespaceId::None);
    }
    /// The number of the attribute's value in Wave's own string table.
    #[inline]
    pub fn attr_value_index(&self, node: NodeId, name: u32) -> Option<u32> {
        let local = &self.names[name as usize];
        let el = self.doc.element(node)?;
        let attrs = el.attrs(self.doc.attr_pool());
        if let Some(a) = attrs
            .iter()
            .find(|a| a.local == *local && a.ns == NamespaceId::None)
        {
            return Some(a.value.index());
        }
        if el.ns == NamespaceId::Html {
            return None;
        }
        attrs
            .iter()
            .find(|a| is_named(a, local))
            .map(|a| a.value.index())
    }
    pub fn attr_text(&self, node: NodeId, name: u32) -> Option<&str> {
        let local = &self.names[name as usize];
        self.doc.attr(node, local).or_else(|| {
            let el = self
                .doc
                .element(node)
                .filter(|el| el.ns != NamespaceId::Html)?;
            let a = el
                .attrs(self.doc.attr_pool())
                .iter()
                .find(|a| is_named(a, local))?;
            self.doc.attr_ns(node, a.ns, &a.local)
        })
    }
    pub fn checked(&self, node: NodeId) -> bool {
        match self.doc.form_control_state(node) {
            Some(
                FormControlState::Checkbox { checked, .. } | FormControlState::Radio { checked },
            ) => *checked,
            Some(_) => false,
            None => self.doc.element(node).is_some_and(|el| {
                el.has_attr(self.doc.attr_pool(), &markup5ever::local_name!("checked"))
            }),
        }
    }
    /// The live value, or `None` when the element shows its `value` attribute.
    pub fn live_value(&self, node: NodeId) -> Option<&str> {
        match self.doc.form_control_state(node) {
            Some(
                FormControlState::TextInput {
                    value,
                    value_dirty: true,
                    ..
                }
                | FormControlState::TextArea {
                    value,
                    value_dirty: true,
                    ..
                },
            ) => Some(value),
            _ => None,
        }
    }
    pub fn selection(&self, node: NodeId) -> (usize, usize) {
        match self.doc.form_control_state(node) {
            Some(
                FormControlState::TextInput { selection, .. }
                | FormControlState::TextArea { selection, .. },
            ) => *selection,
            _ => (0, 0),
        }
    }
    pub fn set_focus(&mut self, node: Option<NodeId>) {
        self.focus = node;
        match node {
            Some(node) => {
                self.doc.set_focus_to(node);
            }
            None => self.doc.clear_focus(),
        }
    }
}

pub const OPS: [&str; 30] = [
    "nodeType",
    "nodeName",
    "localName",
    "parentNode",
    "firstChild",
    "lastChild",
    "nextSibling",
    "previousSibling",
    "ownerDocument",
    "createElement",
    "createTextNode",
    "appendChild",
    "insertBefore",
    "removeChild",
    "get textContent",
    "set textContent",
    "get data",
    "set data",
    "setAttribute",
    "getAttribute",
    "removeAttribute",
    "hasAttribute",
    "get value",
    "set value",
    "get checked",
    "set checked",
    "selection",
    "focus",
    "querySelector",
    "attributeNames",
];
pub static mut COUNTS: [u32; OPS.len()] = [0; OPS.len()];
#[inline(always)]
pub fn count(_op: usize) {
    #[cfg(feature = "count")]
    unsafe {
        COUNTS[_op] += 1;
    }
}
