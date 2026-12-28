// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The XML form of a subtree, as `XMLSerializer.serializeToString` writes it: the namespace
//! declarations, empty-element tags and escaping follow Chrome's output.

use std::borrow::Cow;
use std::collections::HashMap;

use rustc_hash::FxHashSet;
use wasm_bindgen::prelude::*;
use wave_dom::element::{AttrEntry, ElementData, NamespaceId};
use wave_dom::{Document, NodeId, NodeKind};

use crate::dom::tree::{serialized_children, TemplateContents};
use crate::DomHandle;

const XHTML_NS: &str = "http://www.w3.org/1999/xhtml";
pub(crate) const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
pub(crate) const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

const MAX_XML_BYTES: usize = 64 * 1024 * 1024;
struct BoundedOut {
    value: String,
    failed: bool,
}
impl BoundedOut {
    fn push_str(&mut self, value: &str) {
        self.failed = self.failed || value.len() > MAX_XML_BYTES - self.value.len();
        if !self.failed {
            self.value.push_str(value);
        }
    }

    fn push(&mut self, value: char) {
        self.push_str(value.encode_utf8(&mut [0; 4]));
    }
}

// Chrome closes an empty HTML element of these names with " />" and writes every other empty
// HTML element with an end tag; the list is wider than the HTML serializer's void elements.
const SELF_CLOSING: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// An attribute's prefix, local name and namespace, with "" for a missing prefix or namespace,
/// whether the tree stored them or the shim passed them.
#[derive(Clone, Copy)]
struct AttrName<'a> {
    prefix: &'a str,
    local: &'a str,
    ns: &'a str,
}

// The full name of each attribute a script set with setAttributeNS, by element and stored name.
// The tree keeps such an attribute under that one name, so the caller passes the parts.
type ScriptedNames<'a> = HashMap<(NodeId, &'a str), AttrName<'a>>;

enum Step<'a> {
    Open(NodeId),
    Close {
        prefix: Cow<'a, str>,
        local: &'a str,
        bindings: usize,
    },
}

struct XmlWriter<'a> {
    doc: &'a Document,
    templates: &'a TemplateContents,
    scripted: &'a ScriptedNames<'a>,
    // Each prefix in scope with its namespace, innermost last; "" is the default namespace.
    // An element's declarations are truncated away when its end tag is written.
    bindings: Vec<(Cow<'a, str>, &'a str)>,
    // Generated prefixes count up from ns1 across the whole call rather than per element, as
    // Chrome's do, so siblings get ns1 and ns2.
    next_prefix: u32,
    entered: FxHashSet<NodeId>,
    out: BoundedOut,
}

fn builtin_ns_str(ns: NamespaceId) -> &'static str {
    match ns {
        NamespaceId::Html => XHTML_NS,
        NamespaceId::Svg => "http://www.w3.org/2000/svg",
        NamespaceId::MathMl => "http://www.w3.org/1998/Math/MathML",
        NamespaceId::XLink => "http://www.w3.org/1999/xlink",
        NamespaceId::Xml => XML_NS,
        NamespaceId::Xmlns => XMLNS_NS,
        NamespaceId::None | NamespaceId::Custom => "",
    }
}

fn element_ns<'a>(data: &'a ElementData) -> &'a str {
    match data.ns {
        NamespaceId::Custom => data.custom_namespace().map_or("", |ns| &**ns),
        other => builtin_ns_str(other),
    }
}

fn attr_ns<'a>(doc: &'a Document, node: NodeId, attr_index: usize, attr: &AttrEntry) -> &'a str {
    if attr.ns != NamespaceId::Custom {
        return builtin_ns_str(attr.ns);
    }
    let Some(el) = doc.element(node) else {
        return "";
    };
    let slot = el.attr_start.saturating_add(attr_index as u32);
    doc.attr_pool().custom_attr_ns(slot).map_or("", |ns| &**ns)
}

impl<'a> XmlWriter<'a> {
    // An explicit stack, not recursion, as in the HTML writer: a deeply nested DOM overflows
    // the wasm call stack.
    fn write(mut self, node: NodeId) -> Option<String> {
        let mut stack = vec![Step::Open(node)];
        while let Some(step) = stack.pop() {
            if self.out.failed {
                return None;
            }
            match step {
                Step::Open(node) => self.open(node, &mut stack),
                Step::Close {
                    prefix,
                    local,
                    bindings,
                } => {
                    self.out.push_str("</");
                    self.name(&prefix, local);
                    self.out.push('>');
                    self.bindings.truncate(bindings);
                }
            }
        }
        (!self.out.failed).then_some(self.out.value)
    }

    fn attr_name(&self, node: NodeId, attr_index: usize, attr: &'a AttrEntry) -> AttrName<'a> {
        let local: &'a str = &attr.local;
        let ns: &'a str = attr_ns(self.doc, node, attr_index, attr);
        let prefix = self
            .doc
            .attr_prefix(node, attr_index)
            .map_or("", |prefix| &**prefix);
        if prefix.is_empty() && ns.is_empty() {
            if let Some(&scripted) = self.scripted.get(&(node, local)) {
                return scripted;
            }
        }
        AttrName { prefix, local, ns }
    }

    fn namespace_of(&self, prefix: &str) -> Option<&'a str> {
        self.bindings
            .iter()
            .rev()
            .find(|(bound, _)| bound == prefix)
            .map(|(_, ns)| *ns)
    }

    // A prefix in scope for `ns`, other than the default namespace, that no inner declaration has
    // rebound to something else.
    fn prefix_for(&self, ns: &str) -> Option<Cow<'a, str>> {
        let mut seen: FxHashSet<&str> = FxHashSet::default();
        for (bound, bound_ns) in self.bindings.iter().rev() {
            if bound.is_empty() || !seen.insert(bound) {
                continue;
            }
            if *bound_ns == ns {
                return Some(bound.clone());
            }
        }
        None
    }

    fn name(&mut self, prefix: &str, local: &str) {
        if !prefix.is_empty() {
            self.out.push_str(prefix);
            self.out.push(':');
        }
        self.out.push_str(local);
    }

    fn declare(&mut self, prefix: Cow<'a, str>, ns: &'a str) {
        self.out.push_str(" xmlns");
        if !prefix.is_empty() {
            self.out.push(':');
            self.out.push_str(&prefix);
        }
        self.out.push_str("=\"");
        escape(ns, &mut self.out, true);
        self.out.push('"');
        self.bindings.push((prefix, ns));
    }

    // The prefix for a namespaced attribute: its own when that is free or already means its
    // namespace, else one in scope for the namespace, else ns1, ns2... declared here.
    fn attr_prefix(&mut self, name: AttrName<'a>) -> Cow<'a, str> {
        if !name.prefix.is_empty() && name.prefix != "xml" && name.prefix != "xmlns" {
            match self.namespace_of(name.prefix) {
                Some(ns) if ns == name.ns => return Cow::Borrowed(name.prefix),
                None => {
                    self.declare(Cow::Borrowed(name.prefix), name.ns);
                    return Cow::Borrowed(name.prefix);
                }
                Some(_) => {}
            }
        }
        if let Some(prefix) = self.prefix_for(name.ns) {
            return prefix;
        }
        self.generate_prefix(name.ns)
    }

    // A fresh ns1, ns2... prefix for a namespace, declared at the current position.
    fn generate_prefix(&mut self, ns: &'a str) -> Cow<'a, str> {
        let candidate = self.free_prefix();
        self.declare(Cow::Owned(candidate.clone()), ns);
        Cow::Owned(candidate)
    }

    // The next ns1, ns2... prefix that is not already bound, without declaring it.
    fn free_prefix(&mut self) -> String {
        loop {
            let candidate = format!("ns{}", self.next_prefix);
            self.next_prefix += 1;
            if self.namespace_of(&candidate).is_none() {
                return candidate;
            }
        }
    }

    fn push_children(&self, parent: NodeId, stack: &mut Vec<Step<'a>>) {
        let mut child = self.doc.last_child(parent);
        while let Some(id) = child {
            child = self.doc.prev_sibling(id);
            stack.push(Step::Open(id));
        }
    }

    fn open(&mut self, node: NodeId, stack: &mut Vec<Step<'a>>) {
        let doc = self.doc;
        let Some(links) = doc.links(node) else {
            return;
        };
        match links.kind {
            NodeKind::Document | NodeKind::ShadowRoot => {
                return self.push_children(node, stack);
            }
            NodeKind::Comment => {
                let Some(text) = doc.text(node) else {
                    return;
                };
                self.out.push_str("<!--");
                self.out.push_str(text);
                return self.out.push_str("-->");
            }
            NodeKind::Text => {
                let Some(text) = doc.text(node) else {
                    return;
                };
                return escape(text, &mut self.out, false);
            }
            NodeKind::Element => {}
            _ => return,
        }
        let Some(data) = doc.element(node) else {
            return;
        };
        let ns: &'a str = element_ns(data);
        let local: &'a str = &data.local_name;
        let saved = self.bindings.len();
        let id = node;
        let attrs = doc.attr_pool().attrs(data);

        // A carried prefixed declaration always binds; a default one, or a plain xmlns attribute,
        // binds only when it names the element's own namespace.
        let mut default_carried = false;
        let mut own_prefixed: Vec<(&'a str, &'a str)> = Vec::new();
        for (index, attr) in attrs.iter().enumerate() {
            let name = self.attr_name(id, index, attr);
            let value = doc.strings().get(attr.value);
            if name.ns == XMLNS_NS && name.prefix == "xmlns" {
                self.bindings.push((Cow::Borrowed(name.local), value));
                own_prefixed.push((name.local, value));
            } else if name.prefix.is_empty()
                && name.local == "xmlns"
                && value == ns
                && (name.ns == XMLNS_NS || name.ns.is_empty())
            {
                default_carried = true;
            }
        }

        // The element's own prefix names it unless the inherited default already does. A prefix
        // this element declares for another namespace cannot be reused, since that declaration is
        // written too, so a fresh one is generated; a prefix only an ancestor bound is redeclared
        // here. https://w3c.github.io/DOM-Parsing/#dfn-generating-a-qualified-name
        let explicit = data.prefix().map_or("", |prefix| &**prefix);
        let mut prefix: Cow<'a, str> = Cow::Borrowed("");
        let mut prefix_declared = false;
        if ns == XML_NS {
            prefix = Cow::Borrowed("xml");
        } else if !ns.is_empty()
            && !explicit.is_empty()
            && self.namespace_of("").unwrap_or("") != ns
        {
            match own_prefixed.iter().find(|(bound, _)| *bound == explicit) {
                // The element's own declaration already binds its prefix to its namespace.
                Some((_, value)) if *value == ns => prefix = Cow::Borrowed(explicit),
                // The element's own declaration binds it elsewhere, so it cannot be reused.
                Some(_) => {
                    prefix = Cow::Owned(self.free_prefix());
                    prefix_declared = true;
                }
                None => {
                    prefix = Cow::Borrowed(explicit);
                    prefix_declared = self.namespace_of(explicit) != Some(ns);
                }
            }
        }

        self.out.push('<');
        self.name(&prefix, local);
        if prefix_declared {
            self.declare(prefix.clone(), ns);
        }
        if ns != XML_NS {
            if default_carried {
                self.bindings.push((Cow::Borrowed(""), ns));
            } else if prefix.is_empty() && self.namespace_of("").unwrap_or("") != ns {
                self.declare(Cow::Borrowed(""), ns);
            }
        }

        for (index, attr) in attrs.iter().enumerate() {
            let name = self.attr_name(id, index, attr);
            let value = doc.strings().get(attr.value);
            let written: Cow<'a, str> = if name.ns == XMLNS_NS {
                if name.prefix.is_empty() && value != ns {
                    continue; // Chrome drops a default declaration that names another namespace.
                }
                Cow::Borrowed(if name.prefix.is_empty() { "" } else { "xmlns" })
            } else if name.ns == XML_NS {
                Cow::Borrowed("xml")
            } else if name.ns.is_empty() {
                Cow::Borrowed("")
            } else {
                self.attr_prefix(name)
            };
            self.out.push(' ');
            self.name(&written, name.local);
            self.out.push_str("=\"");
            escape(value, &mut self.out, true);
            self.out.push('"');
        }

        if self.out.failed {
            return;
        }
        let children =
            serialized_children(doc, self.templates, node, &mut self.entered).filter(|&parent| {
                doc.links(parent)
                    .is_some_and(|links| links.first_child().is_some())
            });
        let Some(children_parent) = children else {
            if ns != XHTML_NS {
                self.out.push_str("/>");
            } else if SELF_CLOSING.contains(&local) {
                self.out.push_str(" />");
            } else {
                self.out.push_str("></");
                self.name(&prefix, local);
                self.out.push('>');
            }
            self.bindings.truncate(saved);
            return;
        };
        self.out.push('>');
        stack.push(Step::Close {
            prefix,
            local,
            bindings: saved,
        });
        self.push_children(children_parent, stack);
    }
}

fn escape(s: &str, out: &mut BoundedOut, attr: bool) {
    for ch in s.chars() {
        if out.failed {
            break;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\t' if attr => out.push_str("&#9;"),
            '\n' if attr => out.push_str("&#10;"),
            '\r' if attr => out.push_str("&#13;"),
            _ => out.push(ch),
        }
    }
}

impl DomHandle {
    /// The subtree at `node_id` in XML form. `scripted_names` has one line per attribute set with
    /// setAttributeNS: element id, stored name, prefix, local name and namespace, tab-separated.
    /// Returns None when the result would pass `MAX_XML_BYTES`.
    pub(crate) fn xml_text(&self, node_id: u32, scripted_names: &str) -> Option<String> {
        let Some((internal_id, doc)) = self.read_node(node_id) else {
            return Some(String::new());
        };
        if doc.links(internal_id).is_none() {
            return Some(String::new());
        }
        let scripted: ScriptedNames = scripted_names
            .lines()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                let element = self.resolve_node_id(fields.next()?.parse().ok()?)?;
                let stored = fields.next()?;
                let name = AttrName {
                    prefix: fields.next()?,
                    local: fields.next()?,
                    ns: fields.next()?,
                };
                Some(((element, stored), name))
            })
            .collect();
        let templates = self.template_contents.borrow();
        let writer = XmlWriter {
            doc: &doc,
            templates: &templates,
            scripted: &scripted,
            bindings: vec![(Cow::Borrowed("xml"), XML_NS)],
            next_prefix: 1,
            entered: FxHashSet::default(),
            out: BoundedOut {
                value: String::new(),
                failed: false,
            },
        };
        writer.write(internal_id)
    }
}

fn range_error() -> JsValue {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(error) =
            crate::js::boa_bridge::new_v8_error("RangeError", "Invalid string length")
        {
            return error;
        }
    }
    js_sys::RangeError::new("Invalid string length").into()
}

#[wasm_bindgen]
impl DomHandle {
    /// The subtree at `node_id` in XML form; throws a RangeError when it passes `MAX_XML_BYTES`.
    #[wasm_bindgen(js_name = "serializeXml")]
    pub fn serialize_xml(&self, node_id: u32, scripted_names: &str) -> Result<String, JsValue> {
        self.xml_text(node_id, scripted_names)
            .ok_or_else(range_error)
    }
}
