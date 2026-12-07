// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The document an XMLHttpRequest XML response parses into, decoded and checked for
//! well-formedness from the response's bytes, so the page never holds the body as a string.

use std::borrow::Cow;

use encoding_rs::{Encoding, UTF_8};
use usvg::roxmltree;
use wasm_bindgen::prelude::*;

use crate::DomHandle;

/// A well-formed XML response: its document, the encoding the body was decoded with and the
/// document's leading doctype.
#[wasm_bindgen]
pub struct XmlDocument {
    handle: DomHandle,
    encoding: &'static Encoding,
    doctype: Option<Doctype>,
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
        if !is_well_formed(&text, doctype.as_ref()) {
            return None;
        }
        Some(XmlDocument {
            handle: DomHandle::new(&text, base_url),
            encoding,
            doctype,
        })
    }

    /// The name of the encoding the body was decoded with.
    #[wasm_bindgen(getter)]
    pub fn encoding(&self) -> String {
        self.encoding.name().to_string()
    }

    #[wasm_bindgen(getter, js_name = "doctypeName")]
    pub fn doctype_name(&self) -> Option<String> {
        self.doctype.as_ref().map(|d| d.name.clone())
    }

    #[wasm_bindgen(getter, js_name = "doctypePublicId")]
    pub fn doctype_public_id(&self) -> String {
        self.doctype
            .as_ref()
            .map(|d| d.public_id.clone())
            .unwrap_or_default()
    }

    #[wasm_bindgen(getter, js_name = "doctypeSystemId")]
    pub fn doctype_system_id(&self) -> String {
        self.doctype
            .as_ref()
            .map(|d| d.system_id.clone())
            .unwrap_or_default()
    }

    /// The document, consuming this result.
    #[wasm_bindgen(js_name = "intoHandle")]
    pub fn into_handle(self) -> DomHandle {
        self.handle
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

/// Whether `text` is a well-formed XML document. An undeclared entity is no error when the
/// doctype names an external subset, which Kitesurf never reads, unless the document is
/// standalone (XML 1.0, WFC: Entity Declared); the parser stops there, so the rest goes unchecked.
pub(crate) fn is_well_formed(text: &str, doctype: Option<&Doctype>) -> bool {
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    match roxmltree::Document::parse_with_options(text, options) {
        Ok(_) => true,
        Err(roxmltree::Error::UnknownEntityReference(..)) => {
            doctype.is_some_and(|d| d.external) && !is_standalone(text)
        }
        Err(_) => false,
    }
}

fn is_standalone(text: &str) -> bool {
    xml_declaration(text.as_bytes())
        .and_then(|decl| pseudo_attribute(decl, b"standalone"))
        .is_some_and(|value| value == b"yes")
}

/// The doctype before the root element, after whitespace, comments and processing instructions.
/// The scan reads markup well-formed or not; a document that is not well-formed is dropped later.
pub(crate) fn leading_doctype(text: &str) -> Option<Doctype> {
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
    let rest = rest.strip_prefix("<!DOCTYPE")?;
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
