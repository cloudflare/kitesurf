// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tree sink writing html5ever and xml5ever output into a document.

use std::borrow::Cow;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use html5ever::interface::{Attribute, ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::StrTendril;
use html5ever::tree_builder::{FastElementSlices, FastTreeSink};
use html5ever::{local_name, ns, LocalName, Namespace, Prefix, QualName};

use crate::element::NamespaceId;
use crate::{Document, NodeId, NodeKind};

use super::selectedcontent::on_option_closed;
use super::shadow::{
    attach_pending_declarative_shadows, declarative_shadow_mode_from_attrs,
    declared_shadow_options, try_attach_declarative_shadow,
};
use super::stylo::{map_quirks_mode, set_attr_with_style};

/// Tree sink handle pairing a node id with the element name cached for `elem_name`.
#[derive(Clone, Debug)]
pub struct WaveHandle {
    pub(super) id: NodeId,
    pub(super) ns: Namespace,
    pub(super) local: LocalName,
}

impl WaveHandle {
    fn non_element(id: NodeId) -> Self {
        Self {
            id,
            ns: ns!(),
            local: local_name!(""),
        }
    }
}

impl ElemName for &WaveHandle {
    fn ns(&self) -> &Namespace {
        &self.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.local
    }
}

thread_local! {
    static EMPTY_DOCUMENT_STUB: RefCell<Option<Document>> = const { RefCell::new(None) };
}

fn take_empty_stub() -> Document {
    EMPTY_DOCUMENT_STUB
        .with(|slot| slot.borrow_mut().take())
        .unwrap_or_else(Document::new)
}

fn return_empty_stub(stub: Document) {
    EMPTY_DOCUMENT_STUB.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(stub);
        }
    });
}

/// Guard that puts a fragment parse's document back into its slot on normal return or unwind.
pub struct DocRestore<'a> {
    target: &'a mut Document,
    shared: Rc<RefCell<Option<Box<Document>>>>,
}

impl DocRestore<'_> {
    /// Store the finished parse before the guard restores the caller's document.
    pub fn finish(self, parsed: Box<Document>) {
        *self.shared.borrow_mut() = Some(parsed);
    }
}

impl Drop for DocRestore<'_> {
    fn drop(&mut self) {
        let Some(parsed) = self.shared.borrow_mut().take() else {
            return;
        };
        let old_stub = std::mem::replace(&mut *self.target, *parsed);
        return_empty_stub(old_stub);
    }
}

struct SinkDocRef<'a>(RefMut<'a, Option<Box<Document>>>);

impl Deref for SinkDocRef<'_> {
    type Target = Box<Document>;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("parse document is live")
    }
}

impl DerefMut for SinkDocRef<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("parse document is live")
    }
}

struct SinkDocShared<'a>(Ref<'a, Option<Box<Document>>>);

impl Deref for SinkDocShared<'_> {
    type Target = Box<Document>;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("parse document is live")
    }
}

/// One tree change a streaming parse reports between two feeds, in source order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseEvent {
    Element(NodeId),
    StyleClosed(NodeId),
}

/// `html5ever` and `xml5ever` tree sink writing directly into a [`Document`]. One concrete type
/// serves document and fragment parses so the parser is monomorphized once.
pub struct WaveTreeSink {
    doc: Rc<RefCell<Option<Box<Document>>>>,
    root_override: Option<NodeId>,
    declarative_templates: RefCell<Vec<NodeId>>,
    has_templates: Cell<bool>,
    events: RefCell<Vec<ParseEvent>>,
    mark_mutations: Cell<bool>,
}

impl WaveTreeSink {
    /// Create a sink holding `doc` for the duration of parsing.
    pub fn new(doc: Box<Document>) -> Self {
        Self {
            doc: Rc::new(RefCell::new(Some(doc))),
            root_override: None,
            declarative_templates: RefCell::new(Vec::new()),
            has_templates: Cell::new(false),
            events: RefCell::new(Vec::new()),
            mark_mutations: Cell::new(false),
        }
    }

    /// Create a sink that reports `root` as the document handle for fragment parsing.
    pub fn with_root(doc: &mut Document, root: NodeId) -> (Self, DocRestore<'_>) {
        let shared = Rc::new(RefCell::new(Some(Box::new(std::mem::replace(
            doc,
            take_empty_stub(),
        )))));
        let restore = DocRestore {
            target: doc,
            shared: shared.clone(),
        };
        let sink = Self {
            doc: shared,
            root_override: Some(root),
            declarative_templates: RefCell::new(Vec::new()),
            has_templates: Cell::new(false),
            events: RefCell::new(Vec::new()),
            mark_mutations: Cell::new(false),
        };
        (sink, restore)
    }

    /// Mark later parser mutations as script mutations do.
    pub(super) fn start_marking(&self) {
        self.mark_mutations.set(true);
    }

    fn is_marking(&self) -> bool {
        self.mark_mutations.get()
    }

    fn doc(&self) -> SinkDocRef<'_> {
        SinkDocRef(self.doc.borrow_mut())
    }

    fn doc_ref(&self) -> SinkDocShared<'_> {
        SinkDocShared(self.doc.borrow())
    }

    /// Lend the live document between parser calls. No tree-builder borrow may be held.
    pub(super) fn with_document<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        let mut slot = self.doc.borrow_mut();
        let doc = slot.as_mut().expect("parse document is live");
        doc.flush_parse_state();
        f(&mut **doc)
    }

    /// Store the live document between feeds of a stream that owns it outside the sink.
    pub(super) fn put_document(&self, doc: Document) {
        *self.doc.borrow_mut() = Some(Box::new(doc));
    }

    /// Take the live document back between feeds.
    pub(super) fn take_document(&self) -> Document {
        let doc = self
            .doc
            .borrow_mut()
            .take()
            .expect("parse document is live");
        let mut doc = *doc;
        doc.flush_parse_state();
        doc
    }

    pub(super) fn take_events(&self) -> Vec<ParseEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
}
pub(super) struct ParsedAttrName {
    pub(super) local: LocalName,
    pub(super) ns: NamespaceId,
    pub(super) prefix: Option<Prefix>,
    pub(super) m5_ns: Namespace,
}

impl ParsedAttrName {
    fn from_qual(name: QualName) -> Self {
        Self {
            ns: NamespaceId::from_markup5ever(&name.ns),
            m5_ns: name.ns,
            local: name.local,
            prefix: name.prefix,
        }
    }
}
fn apply_attr(doc: &mut Document, node: NodeId, attr: Attribute) {
    let Attribute { name, value } = attr;
    let parsed = ParsedAttrName::from_qual(name);
    set_attr_with_style(doc, node, parsed, &value, true);
}

fn has_exact_attr(doc: &Document, node: NodeId, name: &QualName) -> bool {
    let ns = NamespaceId::from_markup5ever(&name.ns);
    let Some(el) = doc.element(node) else {
        return false;
    };
    let Some(key) = doc.attr_pool.names.find(&name.local, ns) else {
        return false;
    };
    let start = el.attr_start as usize;
    let len = el.attr_len() as usize;
    doc.attr_pool.attrs[start..start + len]
        .iter()
        .enumerate()
        .any(|(rel, attr)| {
            if attr.name != key {
                return false;
            }
            if ns == NamespaceId::Custom {
                doc.attr_pool.custom_attr_ns((start + rel) as u32) == Some(&name.ns)
            } else {
                true
            }
        })
}

fn add_attr_if_missing(doc: &mut Document, node: NodeId, attr: Attribute) {
    let Attribute { name, value } = attr;
    if has_exact_attr(doc, node, &name) {
        return;
    }
    let parsed = ParsedAttrName::from_qual(name);
    set_attr_with_style(doc, node, parsed, &value, false);
}

fn merge_text(doc: &mut Document, node: NodeId, text: &str, mark: bool) -> bool {
    let is_text = doc
        .links(node)
        .is_some_and(|links| links.kind == NodeKind::Text);
    if text.is_empty() || !is_text {
        return false;
    }
    if mark {
        doc.append_text_in_place(node, text)
    } else {
        doc.append_fresh_text_in_place(node, text)
    }
}

fn append_text(doc: &mut Document, parent: NodeId, text: &str, mark: bool) {
    if text.is_empty() {
        return;
    }
    let last = doc.last_child(parent);
    if last.is_some_and(|id| merge_text(doc, id, text, mark)) {
        return;
    }
    let node = doc.create_text(text);
    if node == parent {
        doc.remove_node(node);
        return;
    }
    if mark {
        doc.append_child(parent, node);
    } else {
        doc.append_fresh_child(parent, node);
    }
}
fn insert_text_before(doc: &mut Document, sibling: NodeId, text: &str, mark: bool) {
    if text.is_empty() {
        return;
    }
    let prev = doc.prev_sibling(sibling);
    if prev.is_some_and(|id| merge_text(doc, id, text, mark)) {
        return;
    }
    let node = doc.create_text(text);
    if mark {
        doc.insert_before(sibling, node);
    } else {
        doc.insert_fresh_before(sibling, node);
    }
}

fn finish_style(doc: &mut Document, node: NodeId) {
    let is_style = doc
        .element(node)
        .is_some_and(|el| el.ns().is_html() && *doc.tag_name(el) == local_name!("style"));
    if !is_style {
        return;
    }
    doc.update_style_element(node);
    doc.settle_streamed_style(node);
}
impl TreeSink for WaveTreeSink {
    type Output = Box<Document>;
    type Handle = WaveHandle;
    type ElemName<'a>
        = &'a WaveHandle
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        let fragment = self.root_override.is_some();
        let mut doc = {
            let mut slot = self.doc.borrow_mut();
            match slot.take() {
                Some(doc) => doc,
                None => Box::new(Document::new()),
            }
        };
        let templates = self.declarative_templates.into_inner();
        for template in templates {
            let has_shadow_contents = doc
                .element(template)
                .and_then(|el| el.template_contents())
                .is_some_and(|contents| {
                    doc.links(contents)
                        .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
                });
            if has_shadow_contents {
                doc.set_template_contents(template, None);
            }
            doc.remove_node(template);
        }
        if !fragment && doc.scripting() && self.has_templates.get() {
            attach_pending_declarative_shadows(&mut doc);
        }
        doc.flush_parse_state();
        doc.flush_dirty_controls();
        doc
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        let doc = self.doc_ref();
        let root = self.root_override.unwrap_or_else(|| doc.root());
        WaveHandle::non_element(root)
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        target
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Self::Handle {
        let mut guard = self.doc();
        let doc = &mut **guard;
        let ns = NamespaceId::from_markup5ever(&name.ns);
        let local = name.local.clone();
        let m5_ns = name.ns.clone();
        let id = doc.create_element_parsed(local.clone(), ns, name.prefix);
        if ns == NamespaceId::Custom {
            doc.set_element_custom_namespace(id, m5_ns);
        }
        for attr in attrs {
            apply_attr(doc, id, attr);
        }
        if self.root_override.is_none() && ns.is_html() && matches!(&*local, "link" | "style") {
            doc.note_parser_inserted(id);
        }
        if flags.template {
            self.has_templates.set(true);
            let contents = doc.create_node(NodeKind::Document);
            doc.set_template_contents(id, Some(contents));
        }
        self.events.borrow_mut().push(ParseEvent::Element(id));
        WaveHandle {
            id,
            ns: name.ns,
            local,
        }
    }

    fn create_comment(&self, text: StrTendril) -> Self::Handle {
        WaveHandle::non_element(self.doc().create_comment(&text))
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Self::Handle {
        WaveHandle::non_element(self.doc().create_processing_instruction(&target, &data))
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        match child {
            NodeOrText::AppendNode(node) => {
                if node.id == parent.id {
                    return;
                }
                let mut guard = self.doc();
                let doc = &mut **guard;
                if self.is_marking() {
                    doc.append_child(parent.id, node.id);
                    return;
                }
                let fresh = doc
                    .links(node.id)
                    .is_some_and(|links| links.parent.is_none());
                if fresh {
                    doc.append_fresh_child(parent.id, node.id);
                } else {
                    doc.append_child(parent.id, node.id);
                }
            }
            NodeOrText::AppendText(text) => {
                append_text(&mut self.doc(), parent.id, &text, self.is_marking())
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        let linked = {
            let doc = self.doc_ref();
            doc.links(element.id).is_some_and(|l| l.parent.is_some())
        };
        if linked {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        let mut guard = self.doc();
        let doc = &mut **guard;
        let root = doc.root();
        let node = doc.create_document_type(&name, &public_id, &system_id);
        doc.append_child(root, node);
    }

    fn pop(&self, node: &Self::Handle) {
        let mut guard = self.doc();
        let doc = &mut **guard;
        let Some(links) = doc.links(node.id).cloned() else {
            return;
        };
        let tag = doc.html_tag(node.id);
        let is_option = tag == Some(&local_name!("option"));
        let is_style = tag == Some(&local_name!("style"));
        let is_template = !doc.is_xml() && tag == Some(&local_name!("template"));
        if is_template {
            if self.root_override.is_none()
                && doc.scripting()
                && links
                    .parent
                    .is_some_and(|parent| try_attach_declarative_shadow(doc, node.id, parent))
            {
                return;
            }
            if links.parent.is_none() {
                let shadow_contents = doc
                    .element(node.id)
                    .and_then(|el| el.template_contents())
                    .is_some_and(|contents| {
                        doc.links(contents)
                            .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
                    });
                if shadow_contents {
                    doc.set_template_contents(node.id, None);
                }
                doc.remove_node(node.id);
                return;
            }
        }
        finish_style(doc, node.id);
        if is_style {
            self.events
                .borrow_mut()
                .push(ParseEvent::StyleClosed(node.id));
        }
        doc.finish_control_parse(node.id);
        if is_option {
            on_option_closed(doc, node.id);
        }
    }

    fn allow_declarative_shadow_roots(&self, _intended_parent: &Self::Handle) -> bool {
        self.root_override.is_none() && self.doc_ref().scripting()
    }

    fn maybe_clone_an_option_into_selectedcontent(&self, option: &Self::Handle) {
        let mut guard = self.doc();
        on_option_closed(&mut guard, option.id);
    }

    fn attach_declarative_shadow(
        &self,
        location: &Self::Handle,
        template: &Self::Handle,
        attrs: &[Attribute],
    ) -> bool {
        if self.root_override.is_some() || !self.doc_ref().scripting() {
            return false;
        }
        let Some(mode) = declarative_shadow_mode_from_attrs(attrs) else {
            return false;
        };
        let options =
            declared_shadow_options(|name| attrs.iter().any(|attr| attr.name.local == *name));
        let mut guard = self.doc();
        let doc = &mut **guard;
        let Some(shadow) = doc.attach_shadow(location.id, mode) else {
            return false;
        };
        doc.set_shadow_root_options(shadow, options);
        let Some(contents) = doc
            .element(template.id)
            .and_then(|el| el.template_contents())
        else {
            return false;
        };
        if contents != shadow {
            doc.set_template_contents(template.id, None);
            doc.remove_node(contents);
        }
        doc.set_template_contents(template.id, Some(shadow));
        self.declarative_templates.borrow_mut().push(template.id);
        true
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        let contents = self
            .doc_ref()
            .element(target.id)
            .and_then(|el| el.template_contents())
            .unwrap_or(NodeId::OVERFLOW);
        WaveHandle::non_element(contents)
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x.id == y.id
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.doc().set_quirks_mode(map_quirks_mode(mode));
    }

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        let mut guard = self.doc();
        let doc = &mut **guard;
        let mark = self.is_marking();
        match new_node {
            NodeOrText::AppendNode(node) => {
                if mark {
                    doc.insert_before(sibling.id, node.id);
                    return;
                }
                let fresh = doc
                    .links(node.id)
                    .is_some_and(|links| links.parent.is_none());
                if fresh {
                    doc.insert_fresh_before(sibling.id, node.id);
                } else {
                    doc.insert_before(sibling.id, node.id);
                }
            }
            NodeOrText::AppendText(text) => {
                insert_text_before(doc, sibling.id, &text, mark);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        for attr in attrs {
            add_attr_if_missing(&mut self.doc(), target.id, attr);
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        self.doc().detach_node(target.id);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        if node.id == new_parent.id {
            return;
        }
        let mut guard = self.doc();
        let doc = &mut **guard;
        if doc.links(node.id).is_none() || doc.links(new_parent.id).is_none() {
            return;
        }
        while let Some(child) = doc.links(node.id).and_then(|links| links.first_child()) {
            doc.append_child(new_parent.id, child);
        }
    }
}

impl FastTreeSink for WaveTreeSink {
    fn parent_or_self(&self, handle: &Self::Handle) -> Self::Handle {
        let parent = self
            .doc_ref()
            .links(handle.id)
            .and_then(|links| links.parent);
        parent.map_or_else(|| handle.clone(), WaveHandle::non_element)
    }

    fn append_text_slice(&self, parent: &Self::Handle, text: &str, _known_ascii: bool) {
        append_text(&mut self.doc(), parent.id, text, self.is_marking());
    }

    fn create_and_append_element_slices(
        &self,
        parent: &Self::Handle,
        name: &LocalName,
        slices: &mut FastElementSlices<'_>,
    ) -> Self::Handle {
        let id = {
            let mut guard = self.doc();
            let doc = &mut **guard;
            let id = doc.create_element_parsed(name.clone(), NamespaceId::Html, None);
            let buf = slices.buf;
            let no_ns = ns!();
            for (local, start, end) in slices.attrs.iter_mut() {
                let local = std::mem::take(local);
                let value = buf.get(*start as usize..*end as usize).unwrap_or("");
                let parsed = ParsedAttrName {
                    local,
                    ns: NamespaceId::None,
                    prefix: None,
                    m5_ns: no_ns.clone(),
                };
                set_attr_with_style(doc, id, parsed, value, true);
            }
            if self.root_override.is_none() && matches!(&**name, "link" | "style") {
                doc.note_parser_inserted(id);
            }
            if id != parent.id {
                if self.is_marking() {
                    doc.append_child(parent.id, id);
                } else {
                    doc.append_fresh_child(parent.id, id);
                }
            }
            id
        };
        self.events.borrow_mut().push(ParseEvent::Element(id));
        WaveHandle {
            id,
            ns: ns!(html),
            local: name.clone(),
        }
    }
}
