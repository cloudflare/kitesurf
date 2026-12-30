// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `DOMParser` and `XMLSerializer` bindings.

use markup5ever::{LocalName, Namespace, Prefix};
use wave_dom::element::NamespaceId;
use wave_dom::parse::parse_with_options;
use wave_dom::{Document, NodeId, NodeKind, ParseMode, ParseOptions};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{
    WaveWindState, install_accessor, install_method, make_proto, type_error, with_state,
    with_state_mut,
};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};
use crate::wind_interface;

use super::dom_exception::throw_dom_exception;
use super::helpers::{
    arg, arg_string, define_prop, define_str_prop, get_prop_bool, get_prop_named, new_object_proto,
    opt_string, proto_of_global, registry_get, registry_set, str_value, unwrap_node_arg,
    wrap_node_value,
};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const SVG_NS: &str = "http://www.w3.org/2000/svg";
const MATHML_NS: &str = "http://www.w3.org/1998/Math/MathML";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const PARSERERROR_NS: &str = "http://www.mozilla.org/newlayout/xml/parsererror.xml";

const HTML_VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "menuitem", "meta", "param", "source", "track", "wbr",
];

// ---------------------------------------------------------------------------
// DOMParser
// ---------------------------------------------------------------------------

pub(super) fn dom_parser_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_object(new_object_proto(vm, host, "DOMParser")?))
}

fn is_supported_mime(mime: &str) -> bool {
    matches!(
        mime,
        "text/html" | "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml"
    )
}

fn set_doc_metadata(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_val: Value,
    mime: &str,
    url: &str,
    quirks: bool,
) {
    let Some(obj) = doc_val.as_object() else {
        return;
    };
    define_prop(vm, host, obj, "__ks_detached_document", Value::TRUE);
    define_str_prop(vm, host, obj, "__ks_content_type", mime);
    define_str_prop(vm, host, obj, "URL", url);
    define_str_prop(vm, host, obj, "documentURI", url);
    define_str_prop(vm, host, obj, "baseURI", url);
    let mode = if quirks { "BackCompat" } else { "CSS1Compat" };
    define_str_prop(vm, host, obj, "compatMode", mode);
    define_str_prop(vm, host, obj, "readyState", "complete");
}

fn first_element_child(doc_node: NodeId) -> Option<NodeId> {
    let kids = with_state(|s| s.page.doc.children(doc_node));
    kids.into_iter().find(|&n| {
        with_state(|s| {
            s.page
                .doc
                .links(n)
                .is_some_and(|l| l.kind == NodeKind::Element)
        })
    })
}

fn set_doc_root_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_val: Value,
    root: Option<NodeId>,
) {
    let Some(obj) = doc_val.as_object() else {
        return;
    };
    let value = match root {
        Some(node) => wrap_node_value(vm, node),
        None => Value::NULL,
    };
    define_prop(vm, host, obj, "rootElement", value);
}

fn stamp_owner_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_node: NodeId,
    doc_val: Value,
) {
    let mut stack = with_state(|s| s.page.doc.children(doc_node));
    while let Some(node) = stack.pop() {
        let val = wrap_node_value(vm, node);
        if let Some(obj) = val.as_object() {
            define_prop(vm, host, obj, "__ks_owner_document", doc_val);
        }
        let kids = with_state(|s| s.page.doc.children(node));
        stack.extend(kids);
    }
}

fn parse_html_doc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    html: &str,
    mime: &str,
) -> Result<Value, JsError> {
    let (base_url, viewport) = with_state(|s| (s.url.clone(), s.page.doc.viewport()));
    let opts = ParseOptions {
        mode: ParseMode::Html,
        scripting_enabled: false,
    };
    let parsed = parse_with_options(html, base_url, viewport, opts);
    let quirks = parsed.is_quirks_mode();
    let doc_node = with_state_mut(|s| {
        let doc_node = s.page.doc.create_node(NodeKind::Document);
        copy_html_document(&mut s.page.doc, &parsed, doc_node);
        doc_node
    });
    crate::dom_bindings::mark_subtree_scripts_started(doc_node);
    let url = with_state(|s| s.url.to_string());
    let doc_val = wrap_node_value(vm, doc_node);
    set_doc_metadata(vm, host, doc_val, mime, &url, quirks);
    let root = first_element_child(doc_node);
    set_doc_root_prop(vm, host, doc_val, root);
    stamp_owner_document(vm, host, doc_node, doc_val);
    Ok(doc_val)
}

fn parse_xml_doc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    html: &str,
    mime: &str,
) -> Result<Value, JsError> {
    let (doc_node, root) = with_state_mut(|s| {
        let doc_node = s.page.doc.create_node(NodeKind::Document);
        match XmlParser::new(html).parse(&mut s.page.doc, doc_node) {
            Ok(root) => (doc_node, root),
            Err(()) => {
                let err_doc = s.page.doc.create_node(NodeKind::Document);
                let root = make_parsererror(&mut s.page.doc, err_doc);
                (err_doc, root)
            }
        }
    });
    crate::dom_bindings::mark_subtree_scripts_started(doc_node);
    let url = with_state(|s| s.url.to_string());
    let doc_val = wrap_node_value(vm, doc_node);
    if let Ok(Some(proto)) = proto_of_global(vm, host, "XMLDocument") {
        set_proto_direct(vm, doc_val, Some(proto));
    }
    set_doc_metadata(vm, host, doc_val, mime, &url, false);
    if let Some(obj) = doc_val.as_object() {
        define_prop(vm, host, obj, "__ks_xml_document", Value::TRUE);
    }
    set_doc_root_prop(vm, host, doc_val, Some(root));
    stamp_owner_document(vm, host, doc_node, doc_val);
    Ok(doc_val)
}

pub(super) fn dom_parser_parse_from_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let html = arg_string(vm, host, args, 0)?;
    let mime = arg_string(vm, host, args, 1)?.to_ascii_lowercase();
    if !is_supported_mime(&mime) {
        return Err(type_error("The provided type is not supported."));
    }
    if mime == "text/html" {
        parse_html_doc(vm, host, &html, &mime)
    } else {
        parse_xml_doc(vm, host, &html, &mime)
    }
}

wind_interface! {
    fn install_dom_parser_proto(vm, host, proto) {
        ctor "DOMParser" => dom_parser_ctor;
        method "parseFromString" => dom_parser_parse_from_string;
    }
}

pub(super) fn install_dom_parser(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_dom_parser_proto(vm, host, proto);
}

// ---------------------------------------------------------------------------
// HTML document copy
// ---------------------------------------------------------------------------

fn copy_html_document(dst: &mut Document, src: &Document, doc_node: NodeId) {
    for child in src.children(src.root()) {
        if let Some(copied) = copy_html_node(dst, src, child) {
            dst.append_child(doc_node, copied);
        }
    }
}

fn copy_html_node(dst: &mut Document, src: &Document, node: NodeId) -> Option<NodeId> {
    let links = src.links(node)?;
    match links.kind {
        NodeKind::Element => copy_html_element(dst, src, node),
        NodeKind::Text => Some(dst.create_text(src.text(node).unwrap_or(""))),
        NodeKind::Comment => Some(dst.create_comment(src.text(node).unwrap_or(""))),
        NodeKind::DocumentType => {
            let info = src.doctype_info(node)?;
            Some(dst.create_document_type(&info.name, &info.public_id, &info.system_id))
        }
        NodeKind::ProcessingInstruction => {
            let info = src.pi_info(node)?;
            Some(dst.create_processing_instruction(&info.target, &info.data))
        }
        _ => None,
    }
}

fn copy_html_element(dst: &mut Document, src: &Document, node: NodeId) -> Option<NodeId> {
    let el = src.element(node)?;
    let created = dst.create_element(src.tag_name(el).clone(), el.ns(), el.prefix().cloned());
    if el.ns() == NamespaceId::Custom
        && let Some(ns) = el.custom_namespace()
    {
        dst.set_element_custom_namespace(created, ns.clone());
    }
    copy_html_attrs(dst, src, node, created);
    for child in src.children(node) {
        if let Some(copied) = copy_html_node(dst, src, child) {
            dst.append_child(created, copied);
        }
    }
    Some(created)
}

fn copy_html_attrs(dst: &mut Document, src: &Document, src_node: NodeId, dst_node: NodeId) {
    let Some(el) = src.element(src_node) else {
        return;
    };
    let pool = src.attr_pool();
    let strings = src.strings();
    for (i, entry) in el.attrs(pool).iter().enumerate() {
        let slot = el.attr_start + i as u32;
        let prefix = pool.prefix(slot).cloned();
        let custom = pool.custom_attr_ns(slot).cloned();
        let value = strings.get(entry.value);
        let local = pool.names.name(entry.name).clone();
        let ns = entry.name.ns();
        if ns == NamespaceId::Custom {
            dst.set_attr_with_custom_ns(dst_node, local, ns, prefix, custom.as_ref(), value);
        } else {
            dst.set_attr(dst_node, local, ns, prefix, value);
        }
    }
}

// ---------------------------------------------------------------------------
// XML parsing
// ---------------------------------------------------------------------------

enum Tok {
    Comment,
    Cdata,
    Pi,
    Doctype,
    EndTag,
    StartTag,
    Text,
}

struct ParsedAttr {
    qname: String,
    value: String,
}

struct OpenElem {
    node: NodeId,
    qname: String,
    bindings_len: usize,
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
    entities: Vec<(String, String)>,
    open: Vec<OpenElem>,
    bindings: Vec<(String, String)>,
    root: Option<NodeId>,
    fragment: bool,
}

fn is_name_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic() || !c.is_ascii()
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-' || c == '.' || c == ':'
}

fn is_ncname(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !is_name_start(first) {
        return false;
    }
    chars.all(|c| is_name_char(c) && c != ':')
}

fn split_qname(name: &str) -> Result<(Option<&str>, &str), ()> {
    if name.is_empty() {
        return Err(());
    }
    let mut parts = name.split(':');
    let first = parts.next().unwrap_or("");
    if !is_ncname(first) {
        return Err(());
    }
    match parts.next() {
        None => Ok((None, first)),
        Some(second) => {
            if parts.next().is_some() || !is_ncname(second) {
                return Err(());
            }
            Ok((Some(first), second))
        }
    }
}

fn is_xml_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

fn standard_ns_uri(id: NamespaceId) -> Option<&'static str> {
    match id {
        NamespaceId::Html => Some(HTML_NS),
        NamespaceId::Svg => Some(SVG_NS),
        NamespaceId::MathMl => Some(MATHML_NS),
        NamespaceId::XLink => Some(XLINK_NS),
        NamespaceId::Xml => Some(XML_NS),
        NamespaceId::Xmlns => Some(XMLNS_NS),
        NamespaceId::None | NamespaceId::Custom => None,
    }
}

fn namespace_id_for(uri: Option<&str>) -> NamespaceId {
    match uri {
        Some(u) if !u.is_empty() => match u {
            HTML_NS => NamespaceId::Html,
            SVG_NS => NamespaceId::Svg,
            MATHML_NS => NamespaceId::MathMl,
            XLINK_NS => NamespaceId::XLink,
            XML_NS => NamespaceId::Xml,
            XMLNS_NS => NamespaceId::Xmlns,
            _ => NamespaceId::Custom,
        },
        _ => NamespaceId::None,
    }
}

fn lookup_binding_in<'a>(bindings: &'a [(String, String)], prefix: &str) -> Option<&'a str> {
    bindings
        .iter()
        .rev()
        .find(|(p, _)| p == prefix)
        .map(|(_, u)| u.as_str())
}

fn make_parsererror(doc: &mut Document, doc_node: NodeId) -> NodeId {
    let el = doc.create_element(LocalName::from("parsererror"), NamespaceId::Custom, None);
    doc.set_element_custom_namespace(el, Namespace::from(PARSERERROR_NS));
    let text = doc.create_text("XML Parsing Error");
    doc.append_child(el, text);
    doc.append_child(doc_node, el);
    el
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            entities: Vec::new(),
            open: Vec::new(),
            bindings: Vec::new(),
            root: None,
            fragment: false,
        }
    }

    fn new_fragment(src: &'a str, context_ns: Option<String>) -> Self {
        let mut bindings = Vec::new();
        if let Some(uri) = context_ns.filter(|uri| !uri.is_empty()) {
            bindings.push((String::new(), uri));
        }
        Self {
            src,
            pos: 0,
            entities: Vec::new(),
            open: Vec::new(),
            bindings,
            root: None,
            fragment: true,
        }
    }

    fn parse(mut self, doc: &mut Document, doc_node: NodeId) -> Result<NodeId, ()> {
        while self.pos < self.src.len() {
            match self.next_tok() {
                Tok::Comment => self.parse_comment(doc, doc_node)?,
                Tok::Cdata => self.parse_cdata(doc, doc_node)?,
                Tok::Pi => self.parse_pi(doc, doc_node)?,
                Tok::Doctype => self.parse_doctype(doc, doc_node)?,
                Tok::EndTag => self.parse_end_tag()?,
                Tok::StartTag => self.parse_element(doc, doc_node)?,
                Tok::Text => self.parse_text(doc, doc_node)?,
            }
        }
        if !self.open.is_empty() {
            return Err(());
        }
        self.root.ok_or(())
    }

    fn parse_fragment(mut self, doc: &mut Document, doc_node: NodeId) -> Result<(), ()> {
        while self.pos < self.src.len() {
            match self.next_tok() {
                Tok::Comment => self.parse_comment(doc, doc_node)?,
                Tok::Cdata => self.parse_cdata(doc, doc_node)?,
                Tok::Pi => self.parse_pi(doc, doc_node)?,
                Tok::Doctype => self.parse_doctype(doc, doc_node)?,
                Tok::EndTag => self.parse_end_tag()?,
                Tok::StartTag => self.parse_element(doc, doc_node)?,
                Tok::Text => self.parse_text(doc, doc_node)?,
            }
        }
        if !self.open.is_empty() {
            return Err(());
        }
        Ok(())
    }

    fn next_tok(&self) -> Tok {
        let rest = &self.src[self.pos..];
        if rest.starts_with("<!--") {
            Tok::Comment
        } else if rest.starts_with("<![CDATA[") {
            Tok::Cdata
        } else if rest.starts_with("<?") {
            Tok::Pi
        } else if rest.starts_with("<!DOCTYPE") {
            Tok::Doctype
        } else if rest.starts_with("</") {
            Tok::EndTag
        } else if rest.starts_with('<') {
            Tok::StartTag
        } else {
            Tok::Text
        }
    }

    fn current_parent(&self, doc_node: NodeId) -> NodeId {
        self.open.last().map_or(doc_node, |o| o.node)
    }

    fn next_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn next_char_at(&self, offset: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(offset)
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.next_char() {
            if !is_xml_ws(c) {
                break;
            }
            self.pos += c.len_utf8();
        }
    }

    fn read_name_until(&mut self, stops: &[char]) -> Result<String, ()> {
        let start = self.pos;
        while let Some(c) = self.next_char() {
            if is_xml_ws(c) || stops.contains(&c) {
                break;
            }
            self.pos += c.len_utf8();
        }
        if self.pos == start {
            return Err(());
        }
        Ok(self.src[start..self.pos].to_owned())
    }

    fn parse_quoted(&mut self) -> Result<String, ()> {
        let quote = self.next_char().ok_or(())?;
        if quote != '"' && quote != '\'' {
            return Err(());
        }
        self.pos += 1;
        let start = self.pos;
        let rel = self.src[start..].find(quote).ok_or(())?;
        let end = start + rel;
        let value = self.src[start..end].to_owned();
        self.pos = end + 1;
        Ok(value)
    }

    fn skip_until(&mut self, pattern: &str) -> Result<(), ()> {
        let rel = self.src[self.pos..].find(pattern).ok_or(())?;
        self.pos += rel + pattern.len();
        Ok(())
    }

    fn skip_until_char(&mut self, ch: char) -> Result<(), ()> {
        let rel = self.src[self.pos..].find(ch).ok_or(())?;
        self.pos += rel + ch.len_utf8();
        Ok(())
    }

    fn eat_keyword(&mut self, kw: &str) -> bool {
        let rest = &self.src[self.pos..];
        if !rest.starts_with(kw) {
            return false;
        }
        let next = rest[kw.len()..].chars().next();
        if !next.is_some_and(is_xml_ws) {
            return false;
        }
        self.pos += kw.len();
        true
    }

    fn restore_bindings(&mut self, len: usize) {
        while self.bindings.len() > len {
            self.bindings.pop();
        }
    }

    fn parse_text(&mut self, doc: &mut Document, doc_node: NodeId) -> Result<(), ()> {
        let end = self.src[self.pos..]
            .find('<')
            .map_or(self.src.len(), |i| self.pos + i);
        let raw = self.src[self.pos..end].to_owned();
        self.pos = end;
        if self.open.is_empty() && !self.fragment {
            if raw.chars().any(|c| !is_xml_ws(c)) {
                return Err(());
            }
            return Ok(());
        }
        if raw.contains("]]>") {
            return Err(());
        }
        let text = self.decode_entities(&raw)?;
        if text.is_empty() {
            return Ok(());
        }
        let parent = self.current_parent(doc_node);
        let node = doc.create_text(&text);
        doc.append_child(parent, node);
        Ok(())
    }

    fn parse_comment(&mut self, doc: &mut Document, doc_node: NodeId) -> Result<(), ()> {
        let start = self.pos + 4;
        let rel = self.src[start..].find("-->").ok_or(())?;
        let end = start + rel;
        let data = self.src[start..end].to_owned();
        if data.contains("--") || data.ends_with('-') {
            return Err(());
        }
        self.pos = end + 3;
        let parent = self.current_parent(doc_node);
        let node = doc.create_comment(&data);
        doc.append_child(parent, node);
        Ok(())
    }

    fn parse_cdata(&mut self, doc: &mut Document, doc_node: NodeId) -> Result<(), ()> {
        if self.open.is_empty() {
            return Err(());
        }
        let start = self.pos + 9;
        let rel = self.src[start..].find("]]>").ok_or(())?;
        let end = start + rel;
        let text = self.src[start..end].to_owned();
        self.pos = end + 3;
        let parent = self.current_parent(doc_node);
        let node = doc.create_text(&text);
        doc.append_child(parent, node);
        Ok(())
    }

    fn parse_pi(&mut self, doc: &mut Document, doc_node: NodeId) -> Result<(), ()> {
        let start_pos = self.pos;
        self.pos += 2;
        let target = self.read_name_until(&['?'])?;
        if !is_ncname(&target) && split_qname(&target).is_err() {
            return Err(());
        }
        let data_start = self.pos;
        let rel = self.src[data_start..].find("?>").ok_or(())?;
        let end = data_start + rel;
        let data = self.src[data_start..end].trim().to_owned();
        self.pos = end + 2;
        if target.eq_ignore_ascii_case("xml") {
            return if start_pos == 0 { Ok(()) } else { Err(()) };
        }
        let parent = self.current_parent(doc_node);
        let node = doc.create_processing_instruction(&target, &data);
        doc.append_child(parent, node);
        Ok(())
    }

    fn parse_doctype(&mut self, doc: &mut Document, doc_node: NodeId) -> Result<(), ()> {
        if !self.open.is_empty() || self.root.is_some() {
            return Err(());
        }
        self.pos += 9;
        let after = self.next_char().ok_or(())?;
        if !is_xml_ws(after) {
            return Err(());
        }
        self.skip_ws();
        let name = self.read_name_until(&['[', '>'])?;
        split_qname(&name)?;
        self.skip_ws();
        let mut public_id = String::new();
        let mut system_id = String::new();
        if self.eat_keyword("PUBLIC") {
            self.skip_ws();
            public_id = self.parse_quoted()?;
            self.skip_ws();
            system_id = self.parse_quoted()?;
            self.skip_ws();
        } else if self.eat_keyword("SYSTEM") {
            self.skip_ws();
            system_id = self.parse_quoted()?;
            self.skip_ws();
        }
        if self.src[self.pos..].starts_with('[') {
            self.parse_internal_subset()?;
            self.skip_ws();
        }
        if self.next_char() != Some('>') {
            return Err(());
        }
        self.pos += 1;
        let node = doc.create_document_type(&name, &public_id, &system_id);
        doc.append_child(doc_node, node);
        Ok(())
    }

    fn parse_internal_subset(&mut self) -> Result<(), ()> {
        self.pos += 1;
        loop {
            self.skip_ws();
            if self.pos >= self.src.len() {
                return Err(());
            }
            if self.src[self.pos..].starts_with(']') {
                self.pos += 1;
                return Ok(());
            }
            if self.src[self.pos..].starts_with("<!--") {
                self.skip_until("-->")?;
                continue;
            }
            if self.src[self.pos..].starts_with("<!ENTITY") {
                self.parse_entity_decl()?;
                continue;
            }
            if self.src[self.pos..].starts_with("<!") {
                self.skip_markup_decl()?;
                continue;
            }
            return Err(());
        }
    }

    fn parse_entity_decl(&mut self) -> Result<(), ()> {
        self.pos += 8;
        self.skip_ws();
        let name = self.read_name_until(&['=', '>'])?;
        if !is_ncname(&name) {
            return Err(());
        }
        self.skip_ws();
        let value = self.parse_quoted()?;
        self.skip_ws();
        if self.next_char() != Some('>') {
            return Err(());
        }
        self.pos += 1;
        self.entities.push((name, value));
        Ok(())
    }

    fn skip_markup_decl(&mut self) -> Result<(), ()> {
        self.pos += 2;
        loop {
            let c = self.next_char().ok_or(())?;
            if c == '"' || c == '\'' {
                self.pos += 1;
                self.skip_until_char(c)?;
            } else if c == '>' {
                self.pos += 1;
                return Ok(());
            } else {
                self.pos += c.len_utf8();
            }
        }
    }

    fn parse_end_tag(&mut self) -> Result<(), ()> {
        self.pos += 2;
        let name = self.read_name_until(&['>'])?;
        split_qname(&name)?;
        self.skip_ws();
        if self.next_char() != Some('>') {
            return Err(());
        }
        self.pos += 1;
        let Some(open) = self.open.pop() else {
            return Err(());
        };
        if open.qname != name {
            return Err(());
        }
        self.restore_bindings(open.bindings_len);
        Ok(())
    }

    fn validate_attr_name(&self, name: &str) -> Result<(), ()> {
        if name == "xmlns" {
            return Ok(());
        }
        if let Some(rest) = name.strip_prefix("xmlns:") {
            if rest == "xmlns" || !is_ncname(rest) {
                return Err(());
            }
            return Ok(());
        }
        split_qname(name).map(|_| ())
    }

    fn parse_attrs(&mut self) -> Result<(Vec<ParsedAttr>, bool), ()> {
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            let c = self.next_char().ok_or(())?;
            if c == '/' && self.next_char_at(1) != Some('>') {
                return Err(());
            }
            if c == '/' {
                self.pos += 2;
                return Ok((attrs, true));
            }
            if c == '>' {
                self.pos += 1;
                return Ok((attrs, false));
            }
            let name = self.read_name_until(&['=', '/', '>'])?;
            self.validate_attr_name(&name)?;
            self.skip_ws();
            if self.next_char() != Some('=') {
                return Err(());
            }
            self.pos += 1;
            self.skip_ws();
            let quote = self.next_char().ok_or(())?;
            if quote != '"' && quote != '\'' {
                return Err(());
            }
            self.pos += 1;
            let start = self.pos;
            let rel = self.src[start..].find(quote).ok_or(())?;
            let end = start + rel;
            let raw = &self.src[start..end];
            if raw.contains('<') {
                return Err(());
            }
            let value = self.decode_entities(raw)?;
            self.pos = end + 1;
            if attrs.iter().any(|a| a.qname == name) {
                return Err(());
            }
            attrs.push(ParsedAttr { qname: name, value });
        }
    }

    fn push_ns_decls(&mut self, attrs: &[ParsedAttr]) {
        for attr in attrs {
            if attr.qname == "xmlns" {
                self.bindings.push((String::new(), attr.value.clone()));
                continue;
            }
            if let Some(rest) = attr.qname.strip_prefix("xmlns:") {
                self.bindings.push((rest.to_owned(), attr.value.clone()));
            }
        }
    }

    fn resolve_element_ns(&self, prefix: Option<&str>) -> Result<Option<String>, ()> {
        match prefix {
            Some("xml") => Ok(Some(XML_NS.to_owned())),
            Some(p) => {
                let uri = lookup_binding_in(&self.bindings, p).ok_or(())?;
                if uri.is_empty() {
                    return Err(());
                }
                Ok(Some(uri.to_owned()))
            }
            None => {
                let uri = lookup_binding_in(&self.bindings, "").unwrap_or("");
                if uri.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(uri.to_owned()))
                }
            }
        }
    }

    fn parse_element(&mut self, doc: &mut Document, doc_node: NodeId) -> Result<(), ()> {
        self.pos += 1;
        let qname = self.read_name_until(&['/', '>'])?;
        let (prefix, local) = split_qname(&qname)?;
        let prefix = prefix.map(str::to_owned);
        let local = local.to_owned();
        let (attrs, self_closing) = self.parse_attrs()?;
        let bindings_len = self.bindings.len();
        self.push_ns_decls(&attrs);
        let ns_uri = self.resolve_element_ns(prefix.as_deref())?;
        let ns_id = namespace_id_for(ns_uri.as_deref());
        let prefix_atom = prefix.as_deref().map(Prefix::from);
        let el = doc.create_element(LocalName::from(local.as_str()), ns_id, prefix_atom);
        if ns_id == NamespaceId::Custom
            && let Some(uri) = &ns_uri
        {
            doc.set_element_custom_namespace(el, Namespace::from(uri.as_str()));
        }
        let parent = self.current_parent(doc_node);
        if !self.fragment {
            if self.open.is_empty() && self.root.is_some() {
                return Err(());
            }
            if self.open.is_empty() {
                self.root = Some(el);
            }
        }
        doc.append_child(parent, el);
        self.apply_attrs(doc, el, &attrs)?;
        if self_closing {
            self.restore_bindings(bindings_len);
        } else {
            self.open.push(OpenElem {
                node: el,
                qname,
                bindings_len,
            });
        }
        Ok(())
    }

    fn apply_attrs(&self, doc: &mut Document, el: NodeId, attrs: &[ParsedAttr]) -> Result<(), ()> {
        for attr in attrs {
            if attr.qname == "xmlns" {
                doc.set_attr(
                    el,
                    LocalName::from("xmlns"),
                    NamespaceId::Xmlns,
                    None,
                    &attr.value,
                );
                continue;
            }
            if let Some(rest) = attr.qname.strip_prefix("xmlns:") {
                doc.set_attr(
                    el,
                    LocalName::from(rest),
                    NamespaceId::Xmlns,
                    Some(Prefix::from("xmlns")),
                    &attr.value,
                );
                continue;
            }
            apply_normal_attr(doc, el, attr, &self.bindings)?;
        }
        Ok(())
    }

    fn decode_entities(&self, raw: &str) -> Result<String, ()> {
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            let semi = after.find(';').ok_or(())?;
            let name = &after[..semi];
            let text = self.resolve_entity(name)?;
            out.push_str(&text);
            rest = &after[semi + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn resolve_entity(&self, name: &str) -> Result<String, ()> {
        if name.is_empty() {
            return Err(());
        }
        if let Some(rest) = name.strip_prefix('#') {
            let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).map_err(|_| ())?
            } else {
                rest.parse::<u32>().map_err(|_| ())?
            };
            return char::from_u32(code).map(|c| c.to_string()).ok_or(());
        }
        let text = match name {
            "lt" => "<",
            "gt" => ">",
            "amp" => "&",
            "quot" => "\"",
            "apos" => "'",
            _ => {
                return self
                    .entities
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, v)| v.clone())
                    .ok_or(());
            }
        };
        Ok(text.to_owned())
    }
}

fn apply_normal_attr(
    doc: &mut Document,
    el: NodeId,
    attr: &ParsedAttr,
    bindings: &[(String, String)],
) -> Result<(), ()> {
    let (prefix, local) = split_qname(&attr.qname)?;
    let Some(p) = prefix else {
        doc.set_attr(
            el,
            LocalName::from(local),
            NamespaceId::None,
            None,
            &attr.value,
        );
        return Ok(());
    };
    let uri = if p == "xml" {
        XML_NS
    } else {
        lookup_binding_in(bindings, p).ok_or(())?
    };
    if uri.is_empty() {
        return Err(());
    }
    let ns_id = namespace_id_for(Some(uri));
    let prefix_atom = Some(Prefix::from(p));
    if ns_id == NamespaceId::Custom {
        let ns_atom = Namespace::from(uri);
        doc.set_attr_with_custom_ns(
            el,
            LocalName::from(local),
            ns_id,
            prefix_atom,
            Some(&ns_atom),
            &attr.value,
        );
    } else {
        doc.set_attr(el, LocalName::from(local), ns_id, prefix_atom, &attr.value);
    }
    Ok(())
}

fn element_namespace_uri(page: &WavePage, node: NodeId) -> Option<String> {
    let el = page.doc.element(node)?;
    match el.ns() {
        NamespaceId::Custom => el.custom_namespace().map(|ns| ns.to_string()),
        other => standard_ns_uri(other).map(str::to_owned),
    }
}

fn parse_xml_fragment_nodes(
    page: &mut WavePage,
    context: NodeId,
    markup: &str,
) -> Result<Vec<NodeId>, ()> {
    let context_ns = element_namespace_uri(page, context);
    let temp = page.doc.create_node(NodeKind::Document);
    let result = XmlParser::new_fragment(markup, context_ns).parse_fragment(&mut page.doc, temp);
    if result.is_err() {
        page.doc.remove_node(temp);
        return Err(());
    }
    let nodes = page.doc.children(temp);
    for &node in &nodes {
        page.doc.detach_node(node);
    }
    page.doc.remove_node(temp);
    Ok(nodes)
}

fn is_html_tag(page: &WavePage, node: NodeId, tag: &str) -> bool {
    page.namespace(node).is_some_and(|ns| ns.is_html())
        && page.local_name(node).is_some_and(|name| {
            let text: &str = name.as_ref();
            text == tag
        })
}

fn unwrap_body_nodes(page: &WavePage, nodes: Vec<NodeId>) -> Vec<NodeId> {
    let mut out = Vec::new();
    for node in nodes {
        if is_html_tag(page, node, "head") {
            continue;
        }
        if is_html_tag(page, node, "body") {
            out.extend(page.doc.children(node));
            continue;
        }
        if !is_html_tag(page, node, "html") {
            out.push(node);
            continue;
        }
        let kids = page.doc.children(node);
        let body = kids
            .iter()
            .copied()
            .find(|child| is_html_tag(page, *child, "body"));
        if let Some(body) = body {
            out.extend(page.doc.children(body));
        } else {
            out.extend(
                kids.into_iter()
                    .filter(|child| !is_html_tag(page, *child, "head")),
            );
        }
    }
    out
}

fn parse_html_fragment_for_context(
    page: &mut WavePage,
    context: NodeId,
    markup: &str,
) -> Vec<NodeId> {
    let context_local = page
        .local_name(context)
        .cloned()
        .unwrap_or_else(|| LocalName::from("div"));
    let context_ns = page.namespace(context).unwrap_or(NamespaceId::Html);
    let frag = page
        .doc
        .parse_fragment(markup, context_local, context_ns, false);
    let nodes = page.doc.children(frag);
    for &node in &nodes {
        page.doc.detach_node(node);
    }
    page.doc.remove_node(frag);
    if is_html_tag(page, context, "body") || is_html_tag(page, context, "html") {
        unwrap_body_nodes(page, nodes)
    } else {
        nodes
    }
}

fn parse_fragment_for_context(
    page: &mut WavePage,
    context: NodeId,
    markup: &str,
    xml: bool,
) -> Result<Vec<NodeId>, ()> {
    if xml {
        return parse_xml_fragment_nodes(page, context, markup);
    }
    Ok(parse_html_fragment_for_context(page, context, markup))
}

fn mark_subtree_scripts_started(page: &WavePage, nodes: &[NodeId]) {
    let mut scripts = Vec::new();
    let mut stack: Vec<NodeId> = nodes.to_vec();
    while let Some(node) = stack.pop() {
        if is_html_tag(page, node, "script") {
            scripts.push(node);
        }
        stack.extend(page.doc.children(node));
    }
    for node in scripts {
        crate::mark_script_started(node);
    }
}

fn settle_inserted_styles(page: &mut WavePage, nodes: &[NodeId]) {
    let mut stack: Vec<NodeId> = nodes.to_vec();
    while let Some(node) = stack.pop() {
        if is_html_tag(page, node, "style") {
            page.doc.update_style_element(node);
        }
        stack.extend(page.doc.children(node));
    }
}

fn is_main_attached(page: &WavePage, node: NodeId) -> bool {
    !page.is_fragment(node) && page.get_root_node(node) == page.doc.root()
}

fn inner_html_target(page: &WavePage, node: NodeId) -> NodeId {
    if is_html_tag(page, node, "template") {
        return page.template_content(node).unwrap_or(node);
    }
    node
}

fn detach_children(page: &mut WavePage, parent: NodeId) -> Vec<NodeId> {
    let old = page.doc.children(parent);
    for &child in &old {
        page.remove_child(parent, child);
    }
    old
}

pub(super) fn node_is_xml_document(page: &WavePage, node: NodeId) -> bool {
    if page.doc.is_xml() {
        return true;
    }
    let root = page.get_root_node(node);
    let doc_root = if page.node_type(root) == 9 {
        root
    } else {
        page.doc.root()
    };
    let first_is_prolog = page.doc.children(doc_root).first().is_some_and(|first| {
        page.doc
            .links(*first)
            .is_some_and(|links| links.kind == NodeKind::Comment)
            && page
                .doc
                .text(*first)
                .is_some_and(|text| text.trim_start().starts_with("?xml"))
    });
    if first_is_prolog {
        return true;
    }
    let Some(el) = page.document_element_of(doc_root) else {
        return false;
    };
    let non_html_ns = page
        .namespace(el)
        .is_some_and(|ns| !ns.is_html() && ns != NamespaceId::None);
    if non_html_ns {
        return true;
    }
    if page.namespace(el).is_none() && doc_root != page.doc.root() {
        return true;
    }
    page.get_attribute(el, &LocalName::from("xmlns"))
        .is_some_and(|(_, value)| value == HTML_NS || value == SVG_NS || value == MATHML_NS)
}

fn valid_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r')
        || (' '..='\u{D7FF}').contains(&c)
        || ('\u{E000}'..='\u{FFFD}').contains(&c)
        || c >= '\u{10000}'
}

fn validate_xml_subtree(doc: &Document, node: NodeId) -> bool {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        let Some(links) = doc.links(cur) else {
            continue;
        };
        if links.kind == NodeKind::Element {
            let Some(el) = doc.element(cur) else {
                return false;
            };
            let name: &str = doc.tag_name(el).as_ref();
            if name.contains(':') {
                return false;
            }
        } else if matches!(
            links.kind,
            NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction
        ) {
            let text = doc.text(cur).unwrap_or("");
            if !text.chars().all(valid_xml_char) {
                return false;
            }
        } else if links.kind == NodeKind::DocumentType {
            continue;
        }
        stack.extend(doc.children(cur));
    }
    true
}

fn serialize_xml_children(page: &WavePage, node: NodeId) -> String {
    let mut state = SerState::new();
    let mut out = String::new();
    for child in page.doc.children(node) {
        let piece = state.serialize_node(&page.doc, page, child, None);
        out.push_str(&piece);
    }
    out
}

fn serialize_xml_node(page: &WavePage, node: NodeId) -> String {
    let mut state = SerState::new();
    state.serialize_node(&page.doc, page, node, None)
}

// ---------------------------------------------------------------------------
// XMLSerializer
// ---------------------------------------------------------------------------

struct SerAttr {
    local: String,
    prefix: Option<String>,
    ns: Option<String>,
    value: String,
}

struct ElInfo {
    local: String,
    prefix: Option<String>,
    ns: Option<String>,
    attrs: Vec<SerAttr>,
}

struct StartTag {
    head: String,
    qualified: String,
    ignore_ns_def: bool,
    child_ns: Option<String>,
}

#[derive(Clone)]
struct SerState {
    ns_prefixes: Vec<(Option<String>, Vec<String>)>,
    prefix_ns: Vec<(String, String)>,
    prefix_index: usize,
}

fn collect_attrs(doc: &Document, node: NodeId) -> Vec<SerAttr> {
    let Some(el) = doc.element(node) else {
        return Vec::new();
    };
    let pool = doc.attr_pool();
    let strings = doc.strings();
    let mut out = Vec::new();
    for (i, entry) in el.attrs(pool).iter().enumerate() {
        let slot = el.attr_start + i as u32;
        let prefix = pool
            .prefix(slot)
            .map(|p| p.to_string())
            .filter(|p| !p.is_empty());
        let ns = match entry.name.ns() {
            NamespaceId::Custom => pool.custom_attr_ns(slot).map(|n| n.to_string()),
            other => standard_ns_uri(other).map(str::to_owned),
        };
        out.push(SerAttr {
            local: pool.names.name(entry.name).to_string(),
            prefix,
            ns,
            value: strings.get(entry.value).to_owned(),
        });
    }
    out
}

fn collect_element(doc: &Document, node: NodeId) -> Option<ElInfo> {
    let el = doc.element(node)?;
    let local = doc.tag_name(el).to_string();
    let prefix = el.prefix().map(|p| p.to_string());
    let ns = match el.ns() {
        NamespaceId::Custom => el.custom_namespace().map(|n| n.to_string()),
        other => standard_ns_uri(other).map(str::to_owned),
    };
    let attrs = collect_attrs(doc, node);
    Some(ElInfo {
        local,
        prefix,
        ns,
        attrs,
    })
}

fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(c),
        }
    }
    out
}

fn push_quoted(out: &mut String, id: &str) {
    out.push('"');
    out.push_str(id);
    out.push('"');
}

fn serialize_doctype(doc: &Document, node: NodeId) -> String {
    let Some(info) = doc.doctype_info(node) else {
        return String::new();
    };
    let mut out = format!("<!DOCTYPE {}", info.name);
    if !info.public_id.is_empty() {
        out.push_str(" PUBLIC ");
        push_quoted(&mut out, &info.public_id);
    }
    if !info.system_id.is_empty() {
        if info.public_id.is_empty() {
            out.push_str(" SYSTEM");
        }
        out.push(' ');
        push_quoted(&mut out, &info.system_id);
    }
    out.push('>');
    out
}

fn serialize_pi(doc: &Document, node: NodeId) -> String {
    let Some(info) = doc.pi_info(node) else {
        return String::new();
    };
    format!("<?{} {}?>", info.target, info.data)
}

fn is_html_void(local: &str) -> bool {
    HTML_VOID.contains(&local)
}

fn inherit_default(inherited: Option<&str>, local_default: &Option<String>) -> Option<String> {
    match local_default {
        Some(ld) if ld != XML_NS => {
            if ld.is_empty() {
                None
            } else {
                Some(ld.clone())
            }
        }
        _ => inherited.map(str::to_owned),
    }
}

fn keep_default_decl(attr: &SerAttr, attrs: &[SerAttr], el_ns: &Option<String>) -> bool {
    let value_matches = attr.value == el_ns.as_deref().unwrap_or("");
    let has_prefixed = attrs.iter().any(|a| a.prefix.as_deref() == Some("xmlns"));
    value_matches && has_prefixed
}

impl SerState {
    fn new() -> Self {
        Self {
            ns_prefixes: vec![(Some(XML_NS.to_owned()), vec!["xml".to_owned()])],
            prefix_ns: vec![("xml".to_owned(), XML_NS.to_owned())],
            prefix_index: 1,
        }
    }

    fn candidates(&self, ns: &Option<String>) -> &[String] {
        self.ns_prefixes
            .iter()
            .find(|(k, _)| k == ns)
            .map(|(_, v)| v.as_slice())
            .unwrap_or(&[])
    }

    fn lookup_prefix_ns(&self, prefix: &str) -> Option<&str> {
        let value = self
            .prefix_ns
            .iter()
            .rev()
            .find(|(p, _)| p == prefix)
            .map(|(_, v)| v.as_str())?;
        if value.is_empty() { None } else { Some(value) }
    }

    fn register_prefix(&mut self, prefix: &str, ns: &Option<String>) {
        if let Some(entry) = self.prefix_ns.iter_mut().find(|(p, _)| p == prefix) {
            entry.1 = ns.clone().unwrap_or_default();
        } else {
            self.prefix_ns
                .push((prefix.to_owned(), ns.clone().unwrap_or_default()));
        }
        if let Some(entry) = self.ns_prefixes.iter_mut().find(|(k, _)| k == ns) {
            entry.1.push(prefix.to_owned());
        } else {
            self.ns_prefixes.push((ns.clone(), vec![prefix.to_owned()]));
        }
    }

    fn generate_prefix(&mut self) -> String {
        let prefix = format!("ns{}", self.prefix_index);
        self.prefix_index += 1;
        prefix
    }

    fn retrieve_preferred(&self, ns: &Option<String>, preferred: Option<&str>) -> Option<String> {
        let list = self.candidates(ns);
        if let Some(p) = preferred
            && list.iter().any(|c| c == p)
        {
            return Some(p.to_owned());
        }
        list.last().cloned()
    }

    fn record_namespace(&mut self, attrs: &[SerAttr]) -> (Option<String>, Vec<(String, String)>) {
        let mut local_default = None;
        let mut local_prefixes = Vec::new();
        for attr in attrs {
            if attr.prefix.is_none() && attr.local == "xmlns" {
                local_default = Some(attr.value.clone());
                continue;
            }
            if attr.prefix.as_deref() != Some("xmlns") {
                continue;
            }
            if attr.value == XML_NS {
                continue;
            }
            let ns_key = if attr.value.is_empty() {
                None
            } else {
                Some(attr.value.clone())
            };
            if self.candidates(&ns_key).iter().any(|p| p == &attr.local) {
                continue;
            }
            self.register_prefix(&attr.local, &ns_key);
            local_prefixes.push((attr.local.clone(), attr.value.clone()));
        }
        (local_default, local_prefixes)
    }

    fn start_tag(
        &mut self,
        info: &ElInfo,
        inherited: Option<&str>,
        local_default: &Option<String>,
        local_prefixes: &[(String, String)],
    ) -> StartTag {
        let el_ns = info.ns.as_deref();
        if inherited == el_ns {
            let ignore_ns_def = local_default.is_some();
            let qualified = if el_ns == Some(XML_NS) {
                format!("xml:{}", info.local)
            } else {
                info.local.clone()
            };
            return StartTag {
                head: format!("<{qualified}"),
                qualified,
                ignore_ns_def,
                child_ns: inherited.map(str::to_owned),
            };
        }
        let candidate = if info.ns.is_some() {
            self.retrieve_preferred(&info.ns, info.prefix.as_deref())
        } else {
            None
        };
        if let Some(cand) = candidate {
            let qualified = format!("{cand}:{}", info.local);
            return StartTag {
                head: format!("<{qualified}"),
                qualified,
                ignore_ns_def: false,
                child_ns: inherit_default(inherited, local_default),
            };
        }
        if let Some(pref) = &info.prefix {
            let mut p = pref.clone();
            if local_prefixes.iter().any(|(k, _)| k == &p) {
                p = self.generate_prefix();
            }
            self.register_prefix(&p, &info.ns);
            let qualified = format!("{p}:{}", info.local);
            let ns_val = info.ns.as_deref().unwrap_or("");
            let head = format!("<{qualified} xmlns:{p}=\"{}\"", escape_attr(ns_val));
            return StartTag {
                head,
                qualified,
                ignore_ns_def: false,
                child_ns: inherit_default(inherited, local_default),
            };
        }
        let matches = local_default
            .as_deref()
            .is_some_and(|ld| ld == info.ns.as_deref().unwrap_or(""));
        if local_default.is_none() || !matches {
            let qualified = info.local.clone();
            let ns_val = info.ns.as_deref().unwrap_or("");
            let head = format!("<{qualified} xmlns=\"{}\"", escape_attr(ns_val));
            return StartTag {
                head,
                qualified,
                ignore_ns_def: true,
                child_ns: info.ns.clone(),
            };
        }
        let qualified = info.local.clone();
        StartTag {
            head: format!("<{qualified}"),
            qualified,
            ignore_ns_def: false,
            child_ns: info.ns.clone(),
        }
    }

    fn resolve_attr_prefix(
        &mut self,
        ns: &str,
        preferred: Option<&str>,
        local_prefixes: &mut Vec<(String, String)>,
    ) -> (Option<String>, String) {
        if let Some(p) = self.retrieve_preferred(&Some(ns.to_owned()), preferred) {
            return (Some(p), String::new());
        }
        if let Some(pref) = preferred {
            match self.lookup_prefix_ns(pref) {
                Some(mapped) if mapped == ns => return (Some(pref.to_owned()), String::new()),
                Some(_) => {}
                None if local_prefixes.is_empty() => {
                    let decl = format!(" xmlns:{pref}=\"{}\"", escape_attr(ns));
                    self.register_prefix(pref, &Some(ns.to_owned()));
                    local_prefixes.push((pref.to_owned(), ns.to_owned()));
                    return (Some(pref.to_owned()), decl);
                }
                None => {}
            }
        }
        let prefix = self.generate_prefix();
        let decl = format!(" xmlns:{prefix}=\"{}\"", escape_attr(ns));
        self.register_prefix(&prefix, &Some(ns.to_owned()));
        local_prefixes.push((prefix.clone(), ns.to_owned()));
        (Some(prefix), decl)
    }

    fn serialize_attr(
        &mut self,
        attr: &SerAttr,
        attrs: &[SerAttr],
        local_prefixes: &mut Vec<(String, String)>,
        ignore_ns_def: bool,
        el_ns: &Option<String>,
    ) -> String {
        if attr.prefix.is_none() && attr.local == "xmlns" {
            if ignore_ns_def && !keep_default_decl(attr, attrs, el_ns) {
                return String::new();
            }
            return format!(" xmlns=\"{}\"", escape_attr(&attr.value));
        }
        if attr.prefix.as_deref() == Some("xmlns") {
            if attr.value == XML_NS {
                return String::new();
            }
            let local_match = local_prefixes
                .iter()
                .any(|(p, v)| p == &attr.local && v == &attr.value);
            let in_map = self
                .candidates(&Some(attr.value.clone()))
                .iter()
                .any(|p| p == &attr.local);
            if !local_match && in_map {
                return String::new();
            }
            return format!(" xmlns:{}=\"{}\"", attr.local, escape_attr(&attr.value));
        }
        let Some(ans) = attr.ns.clone() else {
            return format!(" {}=\"{}\"", attr.local, escape_attr(&attr.value));
        };
        let (prefix, decl) = self.resolve_attr_prefix(&ans, attr.prefix.as_deref(), local_prefixes);
        let mut out = decl;
        out.push(' ');
        if let Some(p) = prefix {
            out.push_str(&p);
            out.push(':');
        }
        out.push_str(&attr.local);
        out.push_str("=\"");
        out.push_str(&escape_attr(&attr.value));
        out.push('"');
        out
    }

    fn serialize_attrs(
        &mut self,
        attrs: &[SerAttr],
        local_prefixes: &mut Vec<(String, String)>,
        ignore_ns_def: bool,
        el_ns: &Option<String>,
    ) -> String {
        let mut out = String::new();
        for attr in attrs {
            let piece = self.serialize_attr(attr, attrs, local_prefixes, ignore_ns_def, el_ns);
            out.push_str(&piece);
        }
        out
    }

    fn serialize_element(
        &mut self,
        doc: &Document,
        page: &WavePage,
        node: NodeId,
        inherited: Option<&str>,
    ) -> String {
        let Some(info) = collect_element(doc, node) else {
            return String::new();
        };
        let saved_prefixes = self.ns_prefixes.clone();
        let saved_prefix_ns = self.prefix_ns.clone();
        let (local_default, mut local_prefixes) = self.record_namespace(&info.attrs);
        let start = self.start_tag(&info, inherited, &local_default, &local_prefixes);
        let mut markup = start.head;
        let attrs = self.serialize_attrs(
            &info.attrs,
            &mut local_prefixes,
            start.ignore_ns_def,
            &info.ns,
        );
        markup.push_str(&attrs);
        let children = doc.children(node);
        let html_ns = info.ns.as_deref() == Some(HTML_NS);
        let mut skip_end = false;
        if children.is_empty() && !html_ns {
            markup.push_str("/>");
            skip_end = true;
        } else if children.is_empty() && is_html_void(&info.local) {
            markup.push_str(" />");
            skip_end = true;
        } else if children.is_empty() {
            markup.push('>');
        } else {
            markup.push('>');
            for child in children {
                let piece = self.serialize_node(doc, page, child, start.child_ns.as_deref());
                markup.push_str(&piece);
            }
        }
        if !skip_end {
            markup.push_str("</");
            markup.push_str(&start.qualified);
            markup.push('>');
        }
        self.ns_prefixes = saved_prefixes;
        self.prefix_ns = saved_prefix_ns;
        markup
    }

    fn serialize_children(
        &mut self,
        doc: &Document,
        page: &WavePage,
        node: NodeId,
        ns: Option<&str>,
    ) -> String {
        let mut out = String::new();
        for child in doc.children(node) {
            let piece = self.serialize_node(doc, page, child, ns);
            out.push_str(&piece);
        }
        out
    }

    fn serialize_node(
        &mut self,
        doc: &Document,
        page: &WavePage,
        node: NodeId,
        ns: Option<&str>,
    ) -> String {
        if page.is_fragment(node) {
            return self.serialize_children(doc, page, node, ns);
        }
        let Some(links) = doc.links(node) else {
            return String::new();
        };
        match links.kind {
            NodeKind::Element => self.serialize_element(doc, page, node, ns),
            NodeKind::Text => escape_text(doc.text(node).unwrap_or("")),
            NodeKind::Comment => format!("<!--{}-->", doc.text(node).unwrap_or("")),
            NodeKind::Document | NodeKind::ShadowRoot => {
                self.serialize_children(doc, page, node, ns)
            }
            NodeKind::DocumentType => serialize_doctype(doc, node),
            NodeKind::ProcessingInstruction => serialize_pi(doc, node),
        }
    }
}

// ---------------------------------------------------------------------------
// XMLSerializer overrides for namespace-preserving DOM creation
// ---------------------------------------------------------------------------

fn split_qualified(qualified: &str) -> (Option<&str>, &str) {
    match qualified.split_once(':') {
        Some((p, l)) => (Some(p), l),
        None => (None, qualified),
    }
}

fn set_proto_direct(vm: &mut Vm, val: Value, proto: Option<ObjectId>) {
    let (Some(obj), Some(proto)) = (val.as_object(), proto) else {
        return;
    };
    let mut header = vm.heap.header(obj);
    if header.proto == Some(proto) {
        return;
    }
    header.proto = Some(proto);
    vm.heap.set_header(obj, &header);
}

fn document_create_element_ns_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ns_uri = opt_string(vm, host, args, 0)?;
    let qualified = arg_string(vm, host, args, 1)?;
    let (prefix, local) = split_qualified(&qualified);
    let ns_id = namespace_id_for(ns_uri.as_deref());
    let local_name = if ns_id == NamespaceId::Html {
        local.to_ascii_lowercase()
    } else {
        local.to_owned()
    };
    let prefix_atom = prefix.map(Prefix::from);
    let node = with_state_mut(|s| {
        let node =
            s.page
                .doc
                .create_element(LocalName::from(local_name.as_str()), ns_id, prefix_atom);
        if ns_id == NamespaceId::Custom
            && let Some(uri) = &ns_uri
        {
            s.page
                .doc
                .set_element_custom_namespace(node, Namespace::from(uri.as_str()));
        }
        if qualified.eq_ignore_ascii_case("template") {
            let frag = s.page.create_document_fragment();
            s.page.doc.set_template_contents(node, Some(frag));
        }
        node
    });
    let val = wrap_node_value(vm, node);
    if ns_id != NamespaceId::Html && ns_id != NamespaceId::Svg {
        let proto = if ns_id == NamespaceId::MathMl {
            let atom = vm.intern("__ks_mathml_element_proto");
            vm.global_binding(atom)
                .and_then(|binding| binding.value.as_object())
        } else {
            None
        };
        let proto = proto.or(proto_of_global(vm, host, "Element")?);
        set_proto_direct(vm, val, proto);
    }
    if get_prop_bool(vm, host, this, "__ks_detached_document")
        && let Some(obj) = val.as_object()
    {
        define_prop(vm, host, obj, "__ks_owner_document", this);
    }
    Ok(val)
}

fn element_set_attribute_ns_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let ns_uri = opt_string(vm, host, args, 0)?;
    let qualified = arg_string(vm, host, args, 1)?;
    let value = arg_string(vm, host, args, 2)?;
    let (prefix, local) = split_qualified(&qualified);
    let ns_id = namespace_id_for(ns_uri.as_deref());
    let is_html = with_state(|s| s.page.namespace(node).is_some_and(|n| n.is_html()));
    let local_name = if is_html {
        local.to_ascii_lowercase()
    } else {
        local.to_owned()
    };
    let prefix_atom = prefix.map(Prefix::from);
    with_state_mut(|s| {
        if ns_id == NamespaceId::Custom {
            let ns_atom = ns_uri.as_deref().map(Namespace::from);
            s.page.doc.set_attr_with_custom_ns(
                node,
                LocalName::from(local_name.as_str()),
                ns_id,
                prefix_atom,
                ns_atom.as_ref(),
                &value,
            );
        } else {
            s.page.doc.set_attr(
                node,
                LocalName::from(local_name.as_str()),
                ns_id,
                prefix_atom,
                &value,
            );
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn xml_serializer_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_object(new_object_proto(
        vm,
        host,
        "XMLSerializer",
    )?))
}

fn is_attr_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    if !value.is_object() {
        return false;
    }
    let Ok(node_type) = get_prop_named(vm, host, value, "nodeType") else {
        return false;
    };
    node_type.as_i32() == Some(2) || node_type.as_f64() == Some(2.0)
}

pub(super) fn xml_serializer_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    if is_attr_value(vm, host, value) {
        return Ok(str_value(vm, ""));
    }
    let node = unwrap_node_arg(vm, value)?;
    let html = with_state(|s| {
        let mut state = SerState::new();
        state.serialize_node(&s.page.doc, &s.page, node, None)
    });
    Ok(str_value(vm, &html))
}

fn finish_replacement(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    prev: Option<NodeId>,
    next: Option<NodeId>,
) {
    crate::dom_bindings::bump_dom_epoch();
    crate::observers::notify_child_list(parent, added, removed, prev, next);
    if with_state(|s| is_main_attached(&s.page, parent)) {
        crate::dom_bindings::sync_named_properties(vm, host);
    }
    with_state_mut(|s| settle_inserted_styles(&mut s.page, added));
}

fn element_inner_html_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    if !with_state(|s| node_is_xml_document(&s.page, node)) {
        let original = registry_get(vm, host, "origInnerHtmlGet")?;
        return vm.call_value(original, this, args, host);
    }
    let target = with_state(|s| inner_html_target(&s.page, node));
    let valid = with_state(|s| validate_xml_subtree(&s.page.doc, target));
    if !valid {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The node cannot be serialized as XML.",
        ));
    }
    let html = with_state(|s| serialize_xml_children(&s.page, target));
    Ok(str_value(vm, &html))
}

fn set_inner_html_xml(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    html: &str,
) -> Result<Value, JsError> {
    let parsed = with_state_mut(|s| parse_xml_fragment_nodes(&mut s.page, node, html));
    let nodes = parsed
        .map_err(|_| throw_dom_exception(vm, host, "SyntaxError", "Invalid XML fragment."))?;
    with_state(|s| mark_subtree_scripts_started(&s.page, &nodes));
    let target = with_state(|s| inner_html_target(&s.page, node));
    let old = with_state_mut(|s| detach_children(&mut s.page, target));
    let inserted = with_state_mut(|s| {
        let mut ok = true;
        for &child in &nodes {
            ok = s.page.append_child(target, child) && ok;
        }
        s.page.doc.mark_node_dirty(target, true, true);
        ok
    });
    if !inserted {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert this node.",
        ));
    }
    finish_replacement(vm, host, target, &nodes, &old, None, None);
    Ok(Value::UNDEFINED)
}

fn element_inner_html_set_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    let value = arg(args, 0);
    let html = if value.is_null() {
        String::new()
    } else {
        arg_string(vm, host, args, 0)?
    };
    let (is_element, xml) = with_state(|s| {
        (
            s.page.node_type(node) == 1,
            node_is_xml_document(&s.page, node),
        )
    });
    if !is_element {
        let original = registry_get(vm, host, "origInnerHtmlSet")?;
        let html_val = str_value(vm, &html);
        return vm.call_value(original, this, &[html_val], host);
    }
    if xml {
        return set_inner_html_xml(vm, host, node, &html);
    }
    let target = with_state(|s| inner_html_target(&s.page, node));
    let old = with_state_mut(|s| detach_children(&mut s.page, target));
    if !old.is_empty() {
        crate::observers::notify_child_list(target, &[], &old, None, None);
    }
    let original = registry_get(vm, host, "origInnerHtmlSet")?;
    let html_val = str_value(vm, &html);
    vm.call_value(original, this, &[html_val], host)?;
    let new_children = with_state(|s| s.page.doc.children(target));
    with_state(|s| mark_subtree_scripts_started(&s.page, &new_children));
    let main = with_state(|s| is_main_attached(&s.page, target));
    if main && (!old.is_empty() || !new_children.is_empty()) {
        crate::dom_bindings::sync_named_properties(vm, host);
    }
    crate::dom_bindings::bump_dom_epoch();
    with_state_mut(|s| settle_inserted_styles(&mut s.page, &new_children));
    Ok(Value::UNDEFINED)
}

fn element_outer_html_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    if !with_state(|s| node_is_xml_document(&s.page, node)) {
        let html = with_state(|s| s.page.outer_html(node));
        return Ok(str_value(vm, &html));
    }
    let valid = with_state(|s| validate_xml_subtree(&s.page.doc, node));
    if !valid {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The node cannot be serialized as XML.",
        ));
    }
    let html = with_state(|s| serialize_xml_node(&s.page, node));
    Ok(str_value(vm, &html))
}

fn element_outer_html_set_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    let value = arg(args, 0);
    let html = if value.is_null() {
        String::new()
    } else {
        arg_string(vm, host, args, 0)?
    };
    let (parent, prev, next, xml) = with_state(|s| {
        let parent = s.page.parent_node(node);
        let xml = parent.is_some_and(|p| node_is_xml_document(&s.page, p));
        (
            parent,
            s.page.prev_sibling(node),
            s.page.next_sibling(node),
            xml,
        )
    });
    let Some(parent) = parent else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NoModificationAllowedError",
            "The element has no parent node.",
        ));
    };
    if with_state(|s| s.page.node_type(parent) == 9) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NoModificationAllowedError",
            "Cannot set outerHTML on the document element.",
        ));
    }
    let parsed = with_state_mut(|s| parse_fragment_for_context(&mut s.page, parent, &html, xml));
    let nodes = parsed
        .map_err(|_| throw_dom_exception(vm, host, "SyntaxError", "Invalid XML fragment."))?;
    with_state(|s| mark_subtree_scripts_started(&s.page, &nodes));
    with_state_mut(|s| {
        if s.page.remove_child(parent, node) {
            for &child in &nodes {
                s.page.insert_before(parent, child, next);
            }
        }
    });
    finish_replacement(vm, host, parent, &nodes, &[node], prev, next);
    crate::run_sync_scripts(vm, host);
    Ok(Value::UNDEFINED)
}

fn insert_adjacent_xml_nodes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    parent: NodeId,
    position: &str,
    nodes: &[NodeId],
) -> Result<(), JsError> {
    let (reference, prev, next) = with_state(|s| match position {
        "beforebegin" => (Some(node), s.page.prev_sibling(node), Some(node)),
        "afterbegin" => {
            let first = s.page.first_child(node);
            (first, None, first)
        }
        "beforeend" => (None, s.page.last_child(node), None),
        _ => {
            let next = s.page.next_sibling(node);
            (next, Some(node), next)
        }
    });
    let inserted = with_state_mut(|s| {
        let mut ok = true;
        for &child in nodes {
            ok = s.page.insert_before(parent, child, reference) && ok;
        }
        s.page.doc.mark_node_dirty(parent, true, true);
        ok
    });
    if !inserted {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Cannot insert this node.",
        ));
    }
    finish_replacement(vm, host, parent, nodes, &[], prev, next);
    crate::run_sync_scripts(vm, host);
    Ok(())
}

fn insert_adjacent_html_xml(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    args: &[Value],
) -> Result<Value, JsError> {
    let position = arg_string(vm, host, args, 0)?.to_ascii_lowercase();
    if !matches!(
        position.as_str(),
        "beforebegin" | "afterbegin" | "beforeend" | "afterend"
    ) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "insertAdjacentHTML position is invalid.",
        ));
    }
    let html = arg_string(vm, host, args, 1)?;
    let context = if matches!(position.as_str(), "beforebegin" | "afterend") {
        let parent = with_state(|s| s.page.parent_node(node));
        let Some(parent) = parent else {
            return Err(throw_dom_exception(
                vm,
                host,
                "NoModificationAllowedError",
                "The element has no parent node.",
            ));
        };
        if with_state(|s| s.page.node_type(parent) == 9) {
            return Err(throw_dom_exception(
                vm,
                host,
                "NoModificationAllowedError",
                "Cannot insert relative to the document element.",
            ));
        }
        parent
    } else {
        node
    };
    let parsed = with_state_mut(|s| parse_xml_fragment_nodes(&mut s.page, context, &html));
    let nodes = parsed
        .map_err(|_| throw_dom_exception(vm, host, "SyntaxError", "Invalid XML fragment."))?;
    with_state(|s| mark_subtree_scripts_started(&s.page, &nodes));
    insert_adjacent_xml_nodes(vm, host, node, context, &position, &nodes)?;
    Ok(Value::UNDEFINED)
}

fn element_insert_adjacent_html_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, this)?;
    if !with_state(|s| node_is_xml_document(&s.page, node)) {
        let original = registry_get(vm, host, "origInsertAdjacentHtml")?;
        return vm.call_value(original, this, args, host);
    }
    insert_adjacent_html_xml(vm, host, node, args)
}

fn install_dom_parsing_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Some(element) = proto_of_global(vm, host, "Element").ok().flatten() {
        let key = str_value(vm, "innerHTML");
        if let Ok(Some(desc)) =
            wind::vm::get_own_property_desc(vm, host, Value::from_object(element), key)
        {
            if let Some(getter) = desc.get {
                let _ = registry_set(vm, host, "origInnerHtmlGet", getter);
            }
            if let Some(setter) = desc.set {
                let _ = registry_set(vm, host, "origInnerHtmlSet", setter);
            }
        }
        if let Ok(original) =
            get_prop_named(vm, host, Value::from_object(element), "insertAdjacentHTML")
        {
            let _ = registry_set(vm, host, "origInsertAdjacentHtml", original);
            install_method(
                vm,
                host,
                element,
                "insertAdjacentHTML",
                element_insert_adjacent_html_override,
            );
        }
        install_accessor(
            vm,
            host,
            element,
            "innerHTML",
            Some(element_inner_html_override),
            Some(element_inner_html_set_override),
        );
    }
    for name in ["HTMLElement", "SVGElement", "MathMLElement"] {
        if let Some(proto) = proto_of_global(vm, host, name).ok().flatten() {
            install_accessor(
                vm,
                host,
                proto,
                "outerHTML",
                Some(element_outer_html_override),
                Some(element_outer_html_set_override),
            );
        }
    }
}

wind_interface! {
    fn install_xml_serializer_proto(vm, host, proto) {
        ctor "XMLSerializer" => xml_serializer_ctor;
        method "serializeToString" => xml_serializer_to_string;
    }
}

wind_interface! {
    fn install_element_ns_override(vm, host, proto) {
        method "setAttributeNS" => element_set_attribute_ns_override;
    }
}

wind_interface! {
    fn install_document_ns_override(vm, host, proto) {
        method "createElementNS" => document_create_element_ns_override;
    }
}

pub(super) fn install_xml_serializer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_xml_serializer_proto(vm, host, proto);
    if let Some(element_proto) = proto_of_global(vm, host, "Element").ok().flatten() {
        install_element_ns_override(vm, host, element_proto);
    }
    if let Some(doc_proto) = proto_of_global(vm, host, "Document").ok().flatten() {
        install_document_ns_override(vm, host, doc_proto);
    }
    install_dom_parsing_overrides(vm, host);
}
