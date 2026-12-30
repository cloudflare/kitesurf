// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The document an XML string or an XMLHttpRequest XML response parses into. A response is decoded,
//! parsed by roxmltree, which rejects markup that is not well-formed, and its tree is copied into
//! a wave document with each name's namespace and prefix, so the page never holds the body.

use std::borrow::Cow;

use encoding_rs::{Encoding, UTF_8};
use html5ever::interface::Attribute;
use html5ever::tendril::StrTendril;
use html5ever::{ns, LocalName, Namespace, Prefix, QualName};
use usvg::roxmltree;
use wasm_bindgen::prelude::*;
use wave_dom::{Document, NamespaceId, ParseMode, ParseOptions, Viewport};

use crate::dom::xml::{XMLNS_NS, XML_NS};
use crate::{DomHandle, NodeId};

/// Parsed XML: its document, the encoding the body was decoded with and the document's leading
/// doctype.
#[wasm_bindgen]
pub struct XmlDocument {
    handle: DomHandle,
    encoding: &'static Encoding,
    doctype: Option<Doctype>,
    error: Option<String>,
}

// wasm-bindgen requires this marker for `into_handle`, which takes the result by value. The
// only field that is not unwind-safe is the DomHandle, whose marker in lib.rs gives the reason.
impl std::panic::UnwindSafe for XmlDocument {}

#[derive(Debug, PartialEq)]
pub(crate) struct Doctype {
    pub name: String,
    pub public_id: String,
    pub system_id: String,
    /// Whether it names an external subset (`SYSTEM` or `PUBLIC`), even with an empty literal.
    pub external: bool,
}

#[wasm_bindgen]
impl XmlDocument {
    /// Decodes and checks the body, then parses it into a document at `base_url`. `charset` is
    /// the final MIME type's. Without a document (an encoding the body does not decode in, or
    /// markup that is not well-formed), this returns `undefined`, as the XHR document response
    /// returns null.
    pub fn parse(bytes: &[u8], charset: Option<String>, base_url: &str) -> Option<XmlDocument> {
        let (encoding, text) = decode(bytes, charset.as_deref())?;
        let doctype = leading_doctype(&text);
        let parsed = parse_tree(&text, doctype.as_ref()).ok()?;
        Some(Self::build(&text, Ok(parsed), encoding, doctype, base_url))
    }

    /// What made the markup not well-formed. The document then has what was read before, and an
    /// element that tells the page. Only `parseXml` gives such a document.
    #[wasm_bindgen(getter)]
    pub fn error(&self) -> Option<String> {
        self.error.clone()
    }

    /// The name of the encoding the body was decoded with.
    #[wasm_bindgen(getter)]
    pub fn encoding(&self) -> &str {
        self.encoding.name()
    }

    #[wasm_bindgen(getter, js_name = "doctypeName")]
    pub fn doctype_name(&self) -> Option<String> {
        self.doctype.as_ref().map(|d| d.name.clone())
    }

    #[wasm_bindgen(getter, js_name = "doctypePublicId")]
    pub fn doctype_public_id(&self) -> &str {
        self.doctype.as_ref().map_or("", |d| &d.public_id)
    }

    #[wasm_bindgen(getter, js_name = "doctypeSystemId")]
    pub fn doctype_system_id(&self) -> &str {
        self.doctype.as_ref().map_or("", |d| &d.system_id)
    }

    /// The document, consuming this result.
    #[wasm_bindgen(js_name = "intoHandle")]
    pub fn into_handle(self) -> DomHandle {
        self.handle
    }
}

impl XmlDocument {
    fn build(
        text: &str,
        parsed: Result<Parsed, NotParsed>,
        encoding: &'static Encoding,
        doctype: Option<Doctype>,
        base_url: &str,
    ) -> XmlDocument {
        let handle = DomHandle::build_with(
            text.len(),
            base_url,
            false,
            1280,
            720,
            |base_url, scripting, viewport_w, viewport_h| {
                let new_document = NewDocument::new(base_url, scripting, viewport_w, viewport_h);
                match &parsed {
                    Ok(Parsed::Tree(tree)) => new_document.of_tree(tree),
                    Ok(Parsed::Unchecked) | Err(NotParsed::TooDeep) => new_document.of_text(text),
                    Err(NotParsed::Malformed { read, message }) => {
                        let mut doc = new_document.of_text(&text[..*read]);
                        report_error(&mut doc, message);
                        doc
                    }
                }
            },
        );
        let error = match parsed {
            Err(NotParsed::Malformed { message, .. }) => Some(message),
            _ => None,
        };
        XmlDocument {
            handle,
            encoding,
            doctype,
            error,
        }
    }
}

#[wasm_bindgen]
impl DomHandle {
    /// An XML string as a document, which reports markup that is not well-formed. The string is
    /// decoded already, so an encoding that its declaration names does not count.
    #[wasm_bindgen(js_name = "parseXml")]
    pub fn parse_xml(text: &str, base_url: &str) -> XmlDocument {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let doctype = leading_doctype(text);
        let parsed = parse_tree(text, doctype.as_ref());
        XmlDocument::build(text, parsed, UTF_8, doctype, base_url)
    }
}

/// Decodes the body in its byte order mark's encoding, else `charset`'s, else its XML
/// declaration's, else UTF-8. `None` when the declaration names an encoding that is not
/// supported or the bytes do not decode: XML treats an encoding error as fatal.
pub(crate) fn decode<'a>(
    bytes: &'a [u8],
    charset: Option<&str>,
) -> Option<(&'static Encoding, Cow<'a, str>)> {
    let (encoding, body) = match Encoding::for_bom(bytes) {
        Some((encoding, bom)) => (encoding, &bytes[bom..]),
        None => match charset.and_then(|c| Encoding::for_label(c.trim().as_bytes())) {
            Some(encoding) => (encoding, bytes),
            None => (declared_encoding(bytes)?, bytes),
        },
    };
    let text = if encoding == UTF_8 {
        // UTF-8 borrows the bytes, so the body is not copied.
        Cow::Borrowed(std::str::from_utf8(body).ok()?)
    } else {
        encoding.decode_without_bom_handling_and_without_replacement(body)?
    };
    Some((encoding, text))
}

/// The encoding the XML declaration names, UTF-8 when there is no declaration or it names none,
/// and `None` when it names one that is not supported. A UTF-16 label read as ASCII means UTF-8.
fn declared_encoding(bytes: &[u8]) -> Option<&'static Encoding> {
    let Some(label) = xml_declaration(bytes).and_then(|decl| pseudo_attribute(decl, b"encoding"))
    else {
        return Some(UTF_8);
    };
    Encoding::for_label(label).map(Encoding::output_encoding)
}

/// The XML declaration's contents between `<?xml` and `?>`, if the text starts with one.
fn xml_declaration(bytes: &[u8]) -> Option<&[u8]> {
    let rest = bytes.strip_prefix(b"<?xml")?;
    if !rest.first().copied().is_some_and(is_xml_space) {
        return None;
    }
    // A declaration is short; the bound keeps a body without `?>` from being searched whole.
    let head = &rest[..rest.len().min(1024)];
    let end = head.windows(2).position(|w| w == b"?>")?;
    Some(&head[..end])
}

/// The value of the pseudo-attribute `name` in an XML declaration.
fn pseudo_attribute<'a>(decl: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    let at = decl.windows(name.len()).position(|w| w == name)?;
    let rest = trim_xml_space(&decl[at + name.len()..]).strip_prefix(b"=")?;
    let (&quote, rest) = trim_xml_space(rest).split_first()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let end = rest.iter().position(|&b| b == quote)?;
    Some(&rest[..end])
}

#[derive(Debug)]
pub(crate) enum NotParsed {
    /// Nested deeper than [`MAX_NESTING`], which says nothing about the rest.
    TooDeep,
    /// Not well-formed: the length of the text before the error, and what the error is.
    Malformed { read: usize, message: String },
}

pub(crate) enum Parsed<'input> {
    Tree(roxmltree::Document<'input>),
    /// Well-formed as far as roxmltree read, which stopped at an entity it cannot resolve.
    Unchecked,
}

/// `text` as an XML document, or an error when it is not well-formed. An undeclared entity is no
/// error when the doctype names an external subset, which Kitesurf never reads, unless the
/// document is standalone (XML 1.0, WFC: Entity Declared); roxmltree stops there, so the rest
/// goes unchecked and the forgiving parser builds the document.
pub(crate) fn parse_tree<'input>(
    text: &'input str,
    doctype: Option<&Doctype>,
) -> Result<Parsed<'input>, NotParsed> {
    if let Err((read, message)) = check_entity_declarations(text) {
        return Err(NotParsed::Malformed { read, message });
    }
    if nesting_bound(text) > MAX_NESTING {
        return Err(NotParsed::TooDeep);
    }
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        nodes_limit: 200_000,
        ..Default::default()
    };
    match roxmltree::Document::parse_with_options(text, options) {
        Ok(tree) => Ok(Parsed::Tree(tree)),
        Err(roxmltree::Error::UnknownEntityReference(..))
            if doctype.is_some_and(|d| d.external) && !is_standalone(text) =>
        {
            Ok(Parsed::Unchecked)
        }
        Err(error) => Err(NotParsed::Malformed {
            read: length_read(text, &error),
            message: error.to_string(),
        }),
    }
}

/// How much of `text` counts as read before `error`, without the tag that the error is in. A tag
/// that only the end of the text cuts off counts, so its element is in the tree.
fn length_read(text: &str, error: &roxmltree::Error) -> usize {
    let end = match error {
        roxmltree::Error::UnclosedRootNode | roxmltree::Error::UnexpectedEndOfStream => text.len(),
        _ => offset_of(text, error.pos()),
    };
    match text[..end].rfind('<') {
        Some(tag) if end < text.len() && !text[tag..end].contains('>') => tag,
        _ => end,
    }
}

/// The byte offset of a line and a column, which both count from one.
/// A column counts characters.
fn offset_of(text: &str, pos: roxmltree::TextPos) -> usize {
    let lines_before = pos.row.saturating_sub(1) as usize;
    let characters_before = pos.col.saturating_sub(1) as usize;
    let line_start: usize = text
        .split_inclusive('\n')
        .take(lines_before)
        .map(str::len)
        .sum();
    text[line_start..]
        .char_indices()
        .nth(characters_before)
        .map_or(text.len(), |(at, _)| line_start + at)
}

/// The error page fills the window, and an SVG root after the error takes what is left of it.
/// Other documents show the error in place.
const ERROR_PAGE_STYLE: &str =
    "html, body { height: 100% } parsererror + svg { width: 100%; height: 100% }";
const ERROR_STYLE: &str = "display: block; white-space: pre; border: 2px solid #c77; \
    padding: 0 1em 0 1em; margin: 1em; background-color: #fdd; color: black";

/// Puts the error where pages look for it: first in the root element. An SVG root shows no text, so
/// it goes into an HTML document after the error, which is also what there is without a root.
fn report_error(doc: &mut Document, message: &str) {
    let error = create_error(doc, message);
    let document = doc.root();
    let root = doc
        .children(document)
        .into_iter()
        .find(|&id| doc.element(id).is_some());
    let own_root = root.filter(|&id| {
        doc.element(id)
            .is_some_and(|el| el.ns() != NamespaceId::Svg)
    });
    if let Some(parent) = own_root {
        match doc.children(parent).first() {
            Some(&first) => doc.insert_before(first, error),
            None => doc.append_child(parent, error),
        };
        return;
    }
    let html = append_html(doc, document, "html", "");
    if let Some(svg) = root {
        let head = append_html(doc, html, "head", "");
        append_html(doc, head, "style", ERROR_PAGE_STYLE);
        let body = append_html(doc, html, "body", "");
        doc.append_child(body, error);
        doc.append_child(body, svg);
    } else {
        let body = append_html(doc, html, "body", "");
        doc.append_child(body, error);
    }
}

fn create_error(doc: &mut Document, message: &str) -> NodeId {
    let error = create_html(doc, "parsererror", Some(ERROR_STYLE));
    append_html(doc, error, "h3", "This page contains the following errors:");
    append_html(doc, error, "div", message);
    let below = "Below is a rendering of the page up to the first error.";
    append_html(doc, error, "h3", below);
    error
}

fn append_html(doc: &mut Document, parent: NodeId, name: &str, text: &str) -> NodeId {
    let element = create_html(doc, name, None);
    if !text.is_empty() {
        let text = doc.create_text(text);
        doc.append_child(element, text);
    }
    doc.append_child(parent, element);
    element
}

fn create_html(doc: &mut Document, name: &str, style: Option<&str>) -> NodeId {
    let name = QualName::new(None, ns!(html), LocalName::from(name));
    let style = style.map(|value| Attribute {
        name: QualName::new(None, ns!(), LocalName::from("style")),
        value: StrTendril::from_slice(value),
    });
    doc.create_element_with_attrs(name, style.into_iter().collect())
}

/// The deepest nesting parsed; deeper markup gives no document, as Chrome's parser does past
/// 5000 levels. roxmltree recurses once per level, and a page isolate's stack ran out between
/// 1536 and 1792 levels, so this keeps room for the JS frames below the call.
pub(crate) const MAX_NESTING: usize = 512;

/// The entity expansions roxmltree nests before it reports a reference loop.
pub(crate) const ENTITY_DEPTH_LIMIT: usize = 10;

/// The most text that entity references may add to a document.
const MAX_ENTITY_EXPANSION: usize = 16 * 1024 * 1024;

/// Rejects entities that roxmltree would expand without a limit: a value that references another
/// entity, or more references in the body than the longest value allows.
pub(crate) fn check_entity_declarations(text: &str) -> Result<(), (usize, String)> {
    let Some(doctype) = from_doctype(text.strip_prefix('\u{feff}').unwrap_or(text)) else {
        return Ok(());
    };
    let start = text.len() - doctype.len();
    let (end, _) = doctype_extent(doctype.as_bytes(), 0);
    let bytes = &doctype.as_bytes()[..end];
    let (mut entity, mut quote, mut literal_start, mut longest) = (false, None, 0usize, 0usize);
    let mut i = 0;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == q {
                quote = None;
                if entity && references_markup(&doctype[literal_start..i]) {
                    let message = "entity values that reference entities are not supported";
                    return Err((start, message.to_string()));
                }
                if entity {
                    longest = longest.max(i - literal_start);
                }
            }
        } else if let Some(end) = comment_or_instruction_end(bytes, i) {
            i = end;
            continue;
        } else if bytes[i..].starts_with(b"<!ENTITY") {
            entity = true;
        } else if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            literal_start = i + 1;
        } else if bytes[i] == b'>' {
            entity = false;
        }
        i += 1;
    }
    let references = doctype.as_bytes()[end..]
        .iter()
        .filter(|&&b| b == b'&')
        .count();
    if longest.saturating_mul(references) > MAX_ENTITY_EXPANSION {
        return Err((
            start,
            "entity references expand to too much text".to_string(),
        ));
    }
    Ok(())
}

/// Whether an entity value has a reference to another entity, or a character reference to `&` or
/// `<`, which roxmltree reads as markup when it expands the entity.
fn references_markup(value: &str) -> bool {
    value.split('&').skip(1).any(|part| {
        let Some((name, _)) = part.split_once(';') else {
            return true;
        };
        let Some(number) = name.strip_prefix('#') else {
            return !matches!(name, "amp" | "lt" | "gt" | "quot" | "apos");
        };
        let code = match number.strip_prefix('x') {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        code.map_or(true, |code| {
            code == u32::from(b'&') || code == u32::from(b'<')
        })
    })
}

/// The end of the comment or processing instruction at `start`, or `None` when neither is there.
fn comment_or_instruction_end(bytes: &[u8], start: usize) -> Option<usize> {
    let (from, close): (usize, &[u8]) = if bytes[start..].starts_with(b"<!--") {
        (start + 4, b"-->")
    } else if bytes[start..].starts_with(b"<?") {
        (start + 2, b"?>")
    } else {
        return None;
    };
    let at = bytes[from..].windows(close.len()).position(|w| w == close);
    Some(at.map_or(bytes.len(), |at| from + at + close.len()))
}

/// An upper bound on how deep roxmltree nests for `text`: the open elements in the body, plus
/// the deepest literal of the internal subset once per entity expansion, since an entity's
/// replacement text nests where it is referenced, and itself or another entity in it.
pub(crate) fn nesting_bound(text: &str) -> usize {
    let (deepest, literal_depth) = markup_depth(text.as_bytes());
    deepest + ENTITY_DEPTH_LIMIT * literal_depth
}

/// The deepest element nesting in `bytes`, and the deepest in any quoted literal of a `<!…>`
/// declaration among them. Comments, CDATA and processing instructions are skipped.
fn markup_depth(bytes: &[u8]) -> (usize, usize) {
    let skip_past = |from: usize, end: &[u8]| {
        bytes[from..]
            .windows(end.len())
            .position(|w| w == end)
            .map_or(bytes.len(), |at| from + at + end.len())
    };
    let (mut depth, mut deepest, mut literal_depth) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while let Some(at) = bytes[i..].iter().position(|&b| b == b'<') {
        i += at;
        let rest = &bytes[i..];
        if rest.starts_with(b"<!--") {
            i = skip_past(i + 4, b"-->");
        } else if rest.starts_with(b"<![CDATA[") {
            i = skip_past(i + 9, b"]]>");
        } else if rest.starts_with(b"<?") {
            i = skip_past(i + 2, b"?>");
        } else if rest.starts_with(b"<!") {
            let (end, deepest_literal) = doctype_extent(bytes, i);
            literal_depth = literal_depth.max(deepest_literal);
            i = end;
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            i = skip_past(i + 2, b">");
        } else {
            let (end, self_closing) = start_tag_extent(bytes, i);
            if !self_closing {
                depth += 1;
                deepest = deepest.max(depth);
            }
            i = end;
        }
    }
    (deepest, literal_depth)
}

/// The end of the start tag at `start`, past its `>`, and whether it closes itself. Quoted
/// attribute values may hold `>` and `/`.
fn start_tag_extent(bytes: &[u8], start: usize) -> (usize, bool) {
    let mut quote = None;
    for (i, &b) in bytes.iter().enumerate().skip(start + 1) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return (i + 1, bytes[i - 1] == b'/'),
            None => {}
        }
    }
    (bytes.len(), false)
}

/// The end of the `<!…>` declaration at `start`, past its `>`, and the deepest element nesting
/// in its quoted literals. Comments and processing instructions in an internal subset are
/// skipped, so a quote in them does not open a literal.
fn doctype_extent(bytes: &[u8], start: usize) -> (usize, usize) {
    let (mut quote, mut brackets, mut deepest) = (None, 0usize, 0usize);
    let mut literal_start = 0;
    let mut i = start + 2;
    while i < bytes.len() {
        if quote.is_none() {
            if let Some(end) = comment_or_instruction_end(bytes, i) {
                i = end;
                continue;
            }
        }
        let b = bytes[i];
        match quote {
            Some(q) if b == q => {
                quote = None;
                deepest = deepest.max(markup_depth(&bytes[literal_start..i]).0);
            }
            Some(_) => {}
            None if b == b'"' || b == b'\'' => {
                quote = Some(b);
                literal_start = i + 1;
            }
            None if b == b'[' => brackets += 1,
            None if b == b']' => brackets = brackets.saturating_sub(1),
            None if b == b'>' && brackets == 0 => return (i + 1, deepest),
            None => {}
        }
        i += 1;
    }
    (bytes.len(), deepest)
}

/// What every new document starts from, however its tree is made.
/// The base URL falls back to one that relative URLs can resolve against.
struct NewDocument {
    base_url: url::Url,
    viewport: Viewport,
    scripting: bool,
}

impl NewDocument {
    fn new(base_url: &str, scripting: bool, viewport_w: u32, viewport_h: u32) -> Self {
        Self {
            base_url: url::Url::parse(base_url)
                .unwrap_or_else(|_| url::Url::parse("https://kitesurf.local/").expect("valid url")),
            viewport: Viewport {
                width: viewport_w.max(1) as f32,
                height: viewport_h.max(1) as f32,
                hidpi_scale: 1.0,
            },
            scripting,
        }
    }

    fn of_tree(self, tree: &roxmltree::Document) -> Document {
        build_document(tree, self)
    }

    /// The document that the forgiving XML parser makes. It takes whatever roxmltree rejects, and
    /// the names have their namespaces all the same.
    fn of_text(self, text: &str) -> Document {
        let options = ParseOptions {
            mode: ParseMode::Xml,
            scripting_enabled: self.scripting,
        };
        Document::parse_with_options(text, self.base_url, self.viewport, options)
    }
}

/// Copies roxmltree's tree into a new document. Processing instructions are dropped: the DOM
/// has no node for them. Text outside the root element is only whitespace, which XML drops.
fn build_document(tree: &roxmltree::Document, new_document: NewDocument) -> Document {
    let NewDocument {
        base_url,
        viewport,
        scripting,
    } = new_document;
    let mut doc = Document::with_base_url(base_url, viewport);
    doc.set_scripting(scripting);
    doc.set_xml(true);
    let document_id = doc.root();
    let source = tree.input_text();
    // An explicit stack, so a deeply nested document cannot overflow the wasm stack.
    let mut pending: Vec<(roxmltree::Node, NodeId)> = tree
        .root()
        .children()
        .rev()
        .map(|child| (child, document_id))
        .collect();
    while let Some((node, parent_id)) = pending.pop() {
        let id = match node.node_type() {
            roxmltree::NodeType::Element => {
                let name = element_name(source, &node);
                doc.create_element_with_attrs(name, element_attributes(source, &node))
            }
            roxmltree::NodeType::Text if parent_id != document_id => {
                doc.create_text(node.text().unwrap_or_default())
            }
            roxmltree::NodeType::Comment => doc.create_comment(node.text().unwrap_or_default()),
            _ => continue,
        };
        doc.append_child(parent_id, id);
        pending.extend(node.children().rev().map(|child| (child, id)));
    }
    doc
}

fn namespace(uri: Option<&str>) -> Namespace {
    uri.map(Namespace::from).unwrap_or_default()
}

/// The prefix of the qualified name in `source` at `at`, checked against the parsed local name.
/// `None` when the name has no prefix or `at` does not point at it, as for an element that an
/// entity's replacement text declared.
fn source_prefix<'a>(source: &'a str, at: usize, local: &str) -> Option<Option<&'a str>> {
    let rest = source.get(at..)?;
    let end = rest
        .find(|c: char| is_xml_space_char(c) || matches!(c, '/' | '>' | '='))
        .unwrap_or(rest.len());
    match rest[..end].split_once(':') {
        Some((prefix, name)) if name == local => Some(Some(prefix)),
        None if &rest[..end] == local => Some(None),
        _ => None,
    }
}

fn element_name(source: &str, node: &roxmltree::Node) -> QualName {
    let tag = node.tag_name();
    let prefix = source_prefix(source, node.range().start + 1, tag.name()).unwrap_or_else(|| {
        tag.namespace()
            .and_then(|uri| node.lookup_prefix(uri))
            .filter(|p| !p.is_empty())
    });
    QualName::new(
        prefix.map(Prefix::from),
        namespace(tag.namespace()),
        LocalName::from(tag.name()),
    )
}

/// The element's attributes in source order, with its namespace declarations, which roxmltree
/// keeps apart from them.
fn element_attributes(source: &str, node: &roxmltree::Node) -> Vec<Attribute> {
    let mut attributes: Vec<(usize, Attribute)> = node
        .attributes()
        .map(|attr| {
            let at = attr.range_qname().start;
            let prefix = source_prefix(source, at, attr.name()).unwrap_or_else(|| {
                attr.namespace()
                    .and_then(|uri| node.lookup_prefix(uri))
                    .filter(|p| !p.is_empty())
            });
            let name = QualName::new(
                prefix.map(Prefix::from),
                namespace(attr.namespace()),
                LocalName::from(attr.name()),
            );
            (
                at,
                Attribute {
                    name,
                    value: StrTendril::from_slice(attr.value()),
                },
            )
        })
        .collect();
    for (at, prefix) in namespace_declarations(source, node.range().start) {
        // roxmltree binds no element to the `xml` prefix, so its lookup finds nothing.
        let value = match prefix {
            Some("xml") => XML_NS,
            _ => node.lookup_namespace_uri(prefix).unwrap_or_default(),
        };
        let name = match prefix {
            Some(prefix) => QualName::new(
                Some(Prefix::from("xmlns")),
                Namespace::from(XMLNS_NS),
                LocalName::from(prefix),
            ),
            None => QualName::new(None, Namespace::from(XMLNS_NS), LocalName::from("xmlns")),
        };
        attributes.push((
            at,
            Attribute {
                name,
                value: StrTendril::from_slice(value),
            },
        ));
    }
    let order = crate::paint::scene_record::sorted_indices(attributes.len(), &mut |&a, &b| {
        attributes[a].0.cmp(&attributes[b].0)
    });
    let mut slots: Vec<Option<Attribute>> =
        attributes.into_iter().map(|(_, attr)| Some(attr)).collect();
    order
        .into_iter()
        .filter_map(|index| slots[index].take())
        .collect()
}

/// The namespace declarations in the start tag at `start`, with their offsets: `None` for
/// `xmlns`, the prefix for `xmlns:prefix`. The tag is well-formed, so quotes always close.
fn namespace_declarations(source: &str, start: usize) -> Vec<(usize, Option<&str>)> {
    let mut found = Vec::new();
    let Some(tag) = source.get(start..).and_then(|s| s.strip_prefix('<')) else {
        return found;
    };
    let bytes = tag.as_bytes();
    let mut i = bytes
        .iter()
        .position(|&b| is_xml_space(b) || b == b'/' || b == b'>')
        .unwrap_or(bytes.len());
    loop {
        while i < bytes.len() && is_xml_space(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() || matches!(bytes[i], b'/' | b'>') {
            return found;
        }
        let name_start = i;
        while i < bytes.len() && !is_xml_space(bytes[i]) && bytes[i] != b'=' {
            i += 1;
        }
        let name = &tag[name_start..i];
        if name == "xmlns" {
            found.push((start + 1 + name_start, None));
        } else if let Some(prefix) = name.strip_prefix("xmlns:") {
            found.push((start + 1 + name_start, Some(prefix)));
        }
        let Some(quote_at) = bytes[i..].iter().position(|&b| b == b'"' || b == b'\'') else {
            return found;
        };
        let quote = bytes[i + quote_at];
        let value_start = i + quote_at + 1;
        let Some(len) = bytes[value_start..].iter().position(|&b| b == quote) else {
            return found;
        };
        i = value_start + len + 1;
    }
}

fn is_standalone(text: &str) -> bool {
    xml_declaration(text.as_bytes())
        .and_then(|decl| pseudo_attribute(decl, b"standalone"))
        .is_some_and(|value| value == b"yes")
}

/// `text` from its `<!DOCTYPE`, past the comments and processing instructions before it.
fn from_doctype(text: &str) -> Option<&str> {
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(is_xml_space_char);
        if rest.starts_with("<?") {
            rest = &rest[rest[2..].find("?>")? + 4..];
        } else if rest.starts_with("<!--") {
            rest = &rest[rest[4..].find("-->")? + 7..];
        } else {
            break;
        }
    }
    rest.starts_with("<!DOCTYPE").then_some(rest)
}

/// The doctype before the root element, after whitespace, comments and processing instructions.
/// The scan reads markup well-formed or not; a document that is not well-formed is dropped later.
pub(crate) fn leading_doctype(text: &str) -> Option<Doctype> {
    let rest = from_doctype(text)?.strip_prefix("<!DOCTYPE")?;
    if !rest.starts_with(is_xml_space_char) {
        return None;
    }
    let rest = rest.trim_start_matches(is_xml_space_char);
    let name_end = rest
        .find(|c: char| is_xml_space_char(c) || c == '[' || c == '>')
        .unwrap_or(rest.len());
    let (name, rest) = rest.split_at(name_end);
    let rest = rest.trim_start_matches(is_xml_space_char);
    let mut doctype = Doctype {
        name: name.to_string(),
        public_id: String::new(),
        system_id: String::new(),
        external: false,
    };
    if let Some(rest) = rest.strip_prefix("PUBLIC") {
        doctype.external = true;
        let (public_id, rest) = quoted_literal(rest)?;
        doctype.public_id = public_id.to_string();
        doctype.system_id = quoted_literal(rest)
            .map(|(s, _)| s.to_string())
            .unwrap_or_default();
    } else if let Some(rest) = rest.strip_prefix("SYSTEM") {
        doctype.external = true;
        doctype.system_id = quoted_literal(rest)?.0.to_string();
    }
    Some(doctype)
}

/// A literal in quotes after optional whitespace, and the text after it.
fn quoted_literal(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start_matches(is_xml_space_char);
    let quote = text.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let body = &text[1..];
    let end = body.find(quote)?;
    Some((&body[..end], &body[end + 1..]))
}

fn is_xml_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_xml_space_char(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

fn trim_xml_space(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&b| !is_xml_space(b))
        .unwrap_or(bytes.len());
    &bytes[start..]
}
