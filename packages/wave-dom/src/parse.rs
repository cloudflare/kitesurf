// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTML5 and XML parsing into a [`Document`].

use std::borrow::Cow;
use std::cell::RefCell;

use html5ever::interface::{Attribute, ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{FastElementSlices, FastTreeSink};
use html5ever::{local_name, ns, LocalName, Namespace, ParseOpts, Prefix, QualName};
use servo_arc::Arc as ServoArc;
use style::context::QuirksMode as StyleQuirksMode;
use style::properties::parse_style_attribute as parse_style;
use style::stylesheets::CssRuleType as Rule;
use url::Url;
use xml5ever::driver::XmlParseOpts;

use crate::element::NamespaceId;
use crate::{DocType, Document, NodeId, NodeKind, Viewport};

const XHTML_NAMESPACE: &[u8] = b"http://www.w3.org/1999/xhtml";
const DOCTYPE: &[u8] = b"<!DOCTYPE";
const PARSE_CHUNK_BYTES: usize = 64 * 1024;

/// Parse HTML or XHTML, routing to XML when the document sniffs as XHTML.
pub fn parse_html(html: &str, base_url: Url, viewport: Viewport) -> Document {
    if sniff_xhtml(html) {
        parse_xml(html, base_url, viewport)
    } else {
        parse_html_only(html, base_url, viewport)
    }
}

/// Parse input as HTML5 regardless of its content.
pub fn parse_html_only(html: &str, base_url: Url, viewport: Viewport) -> Document {
    let mut doc = Document::with_base_url(base_url, viewport);
    let sink = WaveTreeSink::new(&mut doc);
    let mut opts = ParseOpts::default();
    opts.tokenizer.discard_bom = false;
    feed_str(html5ever::parse_document(sink, opts), html);
    doc
}

/// Parse input as XML/XHTML regardless of its content.
pub fn parse_xml(xml: &str, base_url: Url, viewport: Viewport) -> Document {
    let mut doc = Document::with_base_url(base_url, viewport);
    doc.set_xml(true);
    let sink = WaveTreeSink::new(&mut doc);
    let mut opts = XmlParseOpts::default();
    opts.tokenizer.discard_bom = false;
    feed_str(xml5ever::driver::parse_document(sink, opts), xml);
    doc
}

fn feed_str<S: TendrilSink<html5ever::tendril::fmt::UTF8>>(mut sink: S, input: &str) {
    let mut rest = input.strip_prefix('\u{feff}').unwrap_or(input);
    while !rest.is_empty() {
        let mut end = PARSE_CHUNK_BYTES.min(rest.len());
        while !rest.is_char_boundary(end) {
            end += 1;
        }
        let (chunk, tail) = rest.split_at(end);
        sink.process(StrTendril::from_slice(chunk));
        rest = tail;
    }
    let _ = sink.finish();
}

/// Whether the input starts with an XML declaration, an XHTML doctype, or an XHTML root tag.
pub fn sniff_xhtml(input: &str) -> bool {
    let html = input.strip_prefix('\u{feff}').unwrap_or(input);
    let bytes = html.as_bytes();
    let xml_decl = bytes.starts_with(b"<?xml")
        && bytes
            .get(5)
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b'?');
    if xml_decl {
        return true;
    }
    let Some(prolog_start) = skip_prolog_misc(html, 0) else {
        return false;
    };
    let rest = &html.as_bytes()[prolog_start..];
    if !rest.starts_with(DOCTYPE) {
        return root_html_tag_has_xhtml_namespace(html, prolog_start);
    }
    let Some((doctype_end, mentions_xhtml)) = doctype_info(rest) else {
        return false;
    };
    if mentions_xhtml {
        return true;
    }
    let root_search_start = prolog_start + doctype_end;
    let root_on_doctype_line = skip_prolog_misc(html, root_search_start)
        .is_some_and(|root_start| !html[root_search_start..root_start].contains('\n'));
    root_on_doctype_line && root_html_tag_has_xhtml_namespace(html, root_search_start)
}

fn is_xml_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn skip_xml_whitespace(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(|byte| is_xml_whitespace(*byte)) {
        i += 1;
    }
    i
}

fn skip_past(bytes: &[u8], from: usize, terminator: &[u8]) -> Option<usize> {
    let offset = bytes
        .get(from..)?
        .windows(terminator.len())
        .position(|window| window == terminator)?;
    Some(from + offset + terminator.len())
}

fn skip_prolog_misc(source: &str, mut i: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    loop {
        i = skip_xml_whitespace(bytes, i);
        let rest = bytes.get(i..)?;
        if rest.starts_with(b"<!--") {
            i = skip_past(bytes, i + 4, b"-->")?;
        } else if rest.starts_with(b"<?") {
            i = skip_past(bytes, i + 2, b"?>")?;
        } else {
            return Some(i);
        }
    }
}

fn contains_xhtml_marker(source: &[u8]) -> bool {
    source
        .windows(5)
        .any(|window| window.eq_ignore_ascii_case(b"xhtml"))
}

fn doctype_info(source: &[u8]) -> Option<(usize, bool)> {
    if !source.starts_with(DOCTYPE) {
        return None;
    }
    let mut i = DOCTYPE.len();
    let mut segment_start = i;
    let mut subset_depth = 0usize;
    let mut quote = None;
    let mut mentions_xhtml = false;
    while i < source.len() {
        if let Some(quote_char) = quote {
            if source[i] == quote_char {
                quote = None;
            }
            i += 1;
            continue;
        }
        if source[i..].starts_with(b"<!--") {
            mentions_xhtml |= contains_xhtml_marker(&source[segment_start..i]);
            i = skip_past(source, i + 4, b"-->")?;
            segment_start = i;
            continue;
        }
        match source[i] {
            b'"' | b'\'' => quote = Some(source[i]),
            b'[' => subset_depth += 1,
            b']' => subset_depth = subset_depth.saturating_sub(1),
            b'>' if subset_depth == 0 => {
                mentions_xhtml |= contains_xhtml_marker(&source[segment_start..i]);
                return Some((i + 1, mentions_xhtml));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn xmlns_match(rest: &[u8], i: usize) -> Option<usize> {
    let mut j = skip_xml_whitespace(rest, i + 5);
    if rest.get(j) != Some(&b'=') {
        return None;
    }
    j = skip_xml_whitespace(rest, j + 1);
    let q @ (b'"' | b'\'') = *rest.get(j)? else {
        return None;
    };
    let start = j + 1;
    let offset = rest[start..].iter().position(|b| *b == q)?;
    if &rest[start..start + offset] == XHTML_NAMESPACE {
        Some(start + offset + 1)
    } else {
        None
    }
}

fn root_html_tag_has_xhtml_namespace(source: &str, start: usize) -> bool {
    let bytes = source.as_bytes();
    let Some(rest) = skip_prolog_misc(source, start).and_then(|i| bytes.get(i..)) else {
        return false;
    };
    let is_html = rest
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"<html"));
    let name_ended = rest
        .get(5)
        .is_some_and(|b| is_xml_whitespace(*b) || matches!(b, b'/' | b'>'));
    if !is_html || !name_ended {
        return false;
    }
    let mut i = 5;
    let mut quote = None;
    while i < rest.len() {
        let byte = rest[i];
        if let Some(q) = quote {
            if byte == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(byte, b'"' | b'\'') {
            quote = Some(byte);
            i += 1;
            continue;
        }
        if byte == b'>' {
            return false;
        }
        let is_xmlns = rest.get(i..i + 5).is_some_and(|n| n == b"xmlns")
            && rest.get(i - 1).is_some_and(|b| is_xml_whitespace(*b));
        if is_xmlns && xmlns_match(rest, i).is_some() {
            return true;
        }
        i += 1;
    }
    false
}

/// Tree sink handle pairing a node id with the element name cached for `elem_name`.
#[derive(Clone, Debug)]
pub struct WaveHandle {
    id: NodeId,
    ns: Namespace,
    local: LocalName,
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

/// `html5ever` and `xml5ever` tree sink writing directly into a [`Document`].
pub struct WaveTreeSink<'a> {
    doc: RefCell<&'a mut Document>,
}

impl<'a> WaveTreeSink<'a> {
    /// Create a sink borrowing `doc` for the duration of parsing.
    pub fn new(doc: &'a mut Document) -> Self {
        Self {
            doc: RefCell::new(doc),
        }
    }
}

fn map_quirks_mode(mode: QuirksMode) -> StyleQuirksMode {
    match mode {
        QuirksMode::Quirks => StyleQuirksMode::Quirks,
        QuirksMode::LimitedQuirks => StyleQuirksMode::LimitedQuirks,
        QuirksMode::NoQuirks => StyleQuirksMode::NoQuirks,
    }
}

fn set_attr_with_style(
    doc: &mut Document,
    node: NodeId,
    local: LocalName,
    ns: NamespaceId,
    prefix: Option<Prefix>,
    value: &str,
    fresh: bool,
) {
    let is_style = ns == NamespaceId::None && local == local_name!("style");
    if fresh {
        doc.push_fresh_attr(node, local, ns, prefix, value);
    } else {
        doc.set_attr(node, local, ns, prefix, value);
    }
    if is_style {
        let url = &doc.url_extra_data;
        let quirks = doc.quirks_mode;
        let block = parse_style(value, url, None, quirks, Rule::Style);
        let locked = doc.shared_lock.wrap(block);
        if let Some(el) = doc.element_mut(node) {
            el.set_inline_style(Some(ServoArc::new(locked)));
        }
    }
}

fn apply_attr(doc: &mut Document, node: NodeId, attr: Attribute) {
    let Attribute { name, value } = attr;
    let ns = NamespaceId::from_markup5ever(&name.ns);
    set_attr_with_style(doc, node, name.local, ns, name.prefix, &value, true);
}

fn add_attr_if_missing(doc: &mut Document, node: NodeId, attr: Attribute) {
    let Attribute { name, value } = attr;
    let ns = NamespaceId::from_markup5ever(&name.ns);
    if doc.attr_ns(node, ns, &name.local).is_some() {
        return;
    }
    set_attr_with_style(doc, node, name.local, ns, name.prefix, &value, false);
}

fn merge_text(doc: &mut Document, node: NodeId, text: &str) -> bool {
    let is_text = doc
        .links(node)
        .is_some_and(|links| links.kind == NodeKind::Text);
    !text.is_empty() && is_text && doc.append_text_in_place(node, text)
}

fn append_text(doc: &mut Document, parent: NodeId, text: &str) {
    if text.is_empty() {
        return;
    }
    let last = doc.links(parent).and_then(|links| links.last_child);
    if last.is_some_and(|id| merge_text(doc, id, text)) {
        return;
    }
    let node = doc.create_text(text);
    doc.append_child(parent, node);
}

fn insert_text_before(doc: &mut Document, sibling: NodeId, text: &str) {
    if text.is_empty() {
        return;
    }
    let prev = doc.links(sibling).and_then(|links| links.prev_sibling);
    if prev.is_some_and(|id| merge_text(doc, id, text)) {
        return;
    }
    let node = doc.create_text(text);
    doc.insert_before(sibling, node);
}

fn is_connected_to_root(doc: &Document, node: NodeId) -> bool {
    let mut current = Some(node);
    while let Some(id) = current {
        if id == doc.root() {
            return true;
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    false
}

fn collect_style_text(doc: &Document, node: NodeId) -> String {
    let mut css = String::new();
    let mut child = doc.links(node).and_then(|links| links.first_child);
    while let Some(id) = child {
        let is_text = doc.links(id).is_some_and(|l| l.kind == NodeKind::Text);
        if is_text {
            css.push_str(doc.text(id).unwrap_or(""));
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    css
}

fn finish_style(doc: &mut Document, node: NodeId) {
    let is_style = doc
        .element(node)
        .is_some_and(|el| &*el.local_name == "style");
    if !is_style || !is_connected_to_root(doc, node) {
        return;
    }
    let css = collect_style_text(doc, node);
    doc.add_author_stylesheet(&css);
}

impl TreeSink for WaveTreeSink<'_> {
    type Output = ();
    type Handle = WaveHandle;
    type ElemName<'a>
        = &'a WaveHandle
    where
        Self: 'a;

    fn finish(self) -> Self::Output {}

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        WaveHandle::non_element(self.doc.borrow().root())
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
        let mut guard = self.doc.borrow_mut();
        let doc = &mut **guard;
        let ns = NamespaceId::from_markup5ever(&name.ns);
        let local = name.local.clone();
        let id = doc.create_element(local.clone(), ns, name.prefix);
        for attr in attrs {
            apply_attr(doc, id, attr);
        }
        if flags.template {
            let contents = doc.create_node(NodeKind::Document);
            if let Some(el) = doc.element_mut(id) {
                el.ensure_rare().template_contents = Some(contents);
            }
        }
        WaveHandle {
            id,
            ns: name.ns,
            local,
        }
    }

    fn create_comment(&self, text: StrTendril) -> Self::Handle {
        WaveHandle::non_element(self.doc.borrow_mut().create_comment(&text))
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Self::Handle {
        WaveHandle::non_element(self.doc.borrow_mut().create_comment(""))
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        match child {
            NodeOrText::AppendNode(node) => self.doc.borrow_mut().append_child(parent.id, node.id),
            NodeOrText::AppendText(text) => {
                append_text(&mut self.doc.borrow_mut(), parent.id, &text)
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
            let doc = self.doc.borrow();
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
        self.doc.borrow_mut().doctype = Some(DocType {
            name: name.to_string(),
            public_id: public_id.to_string(),
            system_id: system_id.to_string(),
        });
    }

    fn pop(&self, node: &Self::Handle) {
        finish_style(&mut self.doc.borrow_mut(), node.id);
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        let contents = self
            .doc
            .borrow()
            .element(target.id)
            .and_then(|el| el.template_contents())
            .expect("template contents allocated on element creation");
        WaveHandle::non_element(contents)
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x.id == y.id
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.doc.borrow_mut().set_quirks_mode(map_quirks_mode(mode));
    }

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        let mut guard = self.doc.borrow_mut();
        let doc = &mut **guard;
        match new_node {
            NodeOrText::AppendNode(node) => doc.insert_before(sibling.id, node.id),
            NodeOrText::AppendText(text) => insert_text_before(doc, sibling.id, &text),
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        for attr in attrs {
            add_attr_if_missing(&mut self.doc.borrow_mut(), target.id, attr);
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        self.doc.borrow_mut().detach_node(target.id);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        if node.id == new_parent.id {
            return;
        }
        let mut guard = self.doc.borrow_mut();
        let doc = &mut **guard;
        while let Some(child) = doc.links(node.id).and_then(|links| links.first_child) {
            doc.append_child(new_parent.id, child);
        }
    }
}

impl FastTreeSink for WaveTreeSink<'_> {
    fn append_text_slice(&self, parent: &Self::Handle, text: &str, _known_ascii: bool) {
        append_text(&mut self.doc.borrow_mut(), parent.id, text);
    }

    fn create_and_append_element_slices(
        &self,
        parent: &Self::Handle,
        name: &LocalName,
        slices: &mut FastElementSlices<'_>,
    ) -> Self::Handle {
        let mut guard = self.doc.borrow_mut();
        let doc = &mut **guard;
        let id = doc.create_element(name.clone(), NamespaceId::Html, None);
        let buf = slices.buf;
        for (local, start, end) in slices.attrs.iter_mut() {
            let local = std::mem::take(local);
            let value = buf.get(*start as usize..*end as usize).unwrap_or("");
            set_attr_with_style(doc, id, local, NamespaceId::None, None, value, true);
        }
        doc.append_child(parent.id, id);
        WaveHandle {
            id,
            ns: ns!(html),
            local: name.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_html, parse_html_only, parse_xml, sniff_xhtml, WaveTreeSink};
    use crate::{Document, NodeId, NodeKind, Viewport};
    use html5ever::interface::{ElementFlags, NodeOrText, TreeSink};
    use html5ever::tendril::StrTendril;
    use html5ever::{local_name, ns, LocalName, QualName};
    use style::context::QuirksMode as StyleQuirksMode;
    use url::Url;

    const NS: &str = "http://www.w3.org/1999/xhtml";

    fn base_url() -> Url {
        Url::parse("https://example.test/").expect("static URL parses")
    }

    fn parse(html: &str) -> Document {
        parse_html_only(html, base_url(), Viewport::default())
    }

    fn find_element(doc: &Document, name: &str) -> Option<NodeId> {
        let mut stack = vec![doc.root()];
        while let Some(id) = stack.pop() {
            if doc.element(id).is_some_and(|el| &*el.local_name == name) {
                return Some(id);
            }
            let mut child = doc.links(id).and_then(|l| l.first_child);
            while let Some(child_id) = child {
                stack.push(child_id);
                child = doc.links(child_id).and_then(|l| l.next_sibling);
            }
        }
        None
    }

    fn first_child(doc: &Document, node: NodeId) -> NodeId {
        doc.links(node)
            .and_then(|l| l.first_child)
            .expect("node has a child")
    }

    #[test]
    fn parses_html5_document_with_style_attributes_and_doctype() {
        let html = "<!doctype html><html><head><style>div { color: red; }</style></head>\
                    <body><div id=\"a\" class=\"x y\" style=\"width:10px\">hello</div></body></html>";
        let doc = parse(html);
        assert!(!doc.is_xml());
        assert_eq!(doc.quirks_mode(), StyleQuirksMode::NoQuirks);
        assert_eq!(doc.doctype.as_ref().map(|d| d.name.as_str()), Some("html"));
        assert_eq!(doc.author_stylesheets.len(), 1);
        let div = find_element(&doc, "div").expect("div exists");
        let el = doc.element(div).expect("element data");
        assert_eq!(el.classes(doc.attr_pool()).len(), 2);
        assert!(el.inline_style().is_some());
        assert_eq!(doc.attr(div, &local_name!("style")), Some("width:10px"));
        let child = first_child(&doc, div);
        assert_eq!(doc.text(child), Some("hello"));
        let quirks = parse("<html><body><p>x</p></body></html>");
        assert_eq!(quirks.quirks_mode(), StyleQuirksMode::Quirks);
    }

    #[test]
    fn template_contents_are_inert_and_style_inside_does_not_register() {
        let html = "<!doctype html><html><head><style>body { color: red; }</style></head>\
                    <body><template><style>p { color: blue; }</style>\
                    <div>x</div></template></body></html>";
        let doc = parse(html);
        assert_eq!(doc.author_stylesheets.len(), 1);
        let template = find_element(&doc, "template").expect("template exists");
        let contents = doc
            .element(template)
            .and_then(|el| el.template_contents())
            .expect("template contents");
        assert!(doc
            .links(contents)
            .is_some_and(|l| l.kind == NodeKind::Document));
        assert_eq!(doc.links(template).and_then(|l| l.first_child), None);
        assert!(find_element(&doc, "div").is_none());
    }

    #[test]
    fn xhtml_sniff_and_parse_routing_keep_minified_html() {
        assert!(sniff_xhtml("<?xml version=\"1.0\"?><html></html>"));
        let root = format!("<html xmlns=\"{NS}\"></html>");
        assert!(sniff_xhtml(&root));
        assert!(sniff_xhtml(
            "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\"><html></html>"
        ));
        let minified = "<!DOCTYPE html><html><body><p>xhtml</p></body></html>";
        assert!(!sniff_xhtml(minified));
        assert!(!sniff_xhtml(&format!(
            "<!DOCTYPE html><html><body><p>xmlns=\"{NS}\"</p></body></html>"
        )));
        let xhtml = parse_html(
            &format!("<?xml version=\"1.0\"?><html xmlns=\"{NS}\"><body><p>hi</p></body></html>"),
            base_url(),
            Viewport::default(),
        );
        assert!(xhtml.is_xml());
        let html = parse_html(
            &format!("<!doctype html><html><body><p>xhtml and xmlns=\"{NS}\"</p></body></html>"),
            base_url(),
            Viewport::default(),
        );
        assert!(!html.is_xml());
        let p = find_element(&html, "p").expect("p exists");
        let expected = format!("xhtml and xmlns=\"{NS}\"");
        assert_eq!(html.text(first_child(&html, p)), Some(expected.as_str()));
        assert!(parse_xml("<root><child/></root>", base_url(), Viewport::default()).is_xml());
    }

    #[test]
    fn adjacent_text_chunks_coalesce_into_one_text_node() {
        let mut doc = Document::new();
        {
            let sink = WaveTreeSink::new(&mut doc);
            let document = sink.get_document();
            let name = QualName::new(None, ns!(html), LocalName::from("div"));
            let div = sink.create_element(name, Vec::new(), ElementFlags::default());
            TreeSink::append(&sink, &document, NodeOrText::AppendNode(div.clone()));
            let first = NodeOrText::AppendText(StrTendril::from_slice("hello"));
            TreeSink::append(&sink, &div, first);
            let second = NodeOrText::AppendText(StrTendril::from_slice(" world"));
            TreeSink::append(&sink, &div, second);
        }
        let div = find_element(&doc, "div").expect("div exists");
        let first = first_child(&doc, div);
        assert_eq!(doc.text(first), Some("hello world"));
    }
}
