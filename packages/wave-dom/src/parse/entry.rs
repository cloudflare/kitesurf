// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document and fragment parse entry points and their options.

use url::Url;

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{LocalName, ParseOpts};
use xml5ever::driver::XmlParseOpts;

use crate::element::NamespaceId;
use crate::{Document, NodeId, NodeKind, Viewport};

use super::sink::{WaveHandle, WaveTreeSink};
use super::stream::{parse_html_document, parse_html_fragment_for_element};

const PARSE_CHUNK_BYTES: usize = 64 * 1024;
const ATTR_RESERVE_CAP: usize = 64 * 1024;

fn reserve_parse_pools(doc: &mut Document, total_bytes: usize) {
    let hint = (total_bytes / 128).min(ATTR_RESERVE_CAP);
    doc.attr_pool.attrs.reserve(hint);
    doc.attr_pool.classes.reserve(hint / 2);
}
/// Explicit parsing mode for [`parse_with_options`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ParseMode {
    /// Always use the HTML5 parser, regardless of XML declarations or namespaces.
    #[default]
    Html,
    /// Always use the XML parser.
    Xml,
}

/// Parsing mode and scripting behavior for [`parse_with_options`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseOptions {
    pub mode: ParseMode,
    pub scripting_enabled: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            mode: ParseMode::Html,
            scripting_enabled: true,
        }
    }
}

/// Parse input using explicit [`ParseOptions`].
pub fn parse_with_options(
    input: &str,
    base_url: Url,
    viewport: Viewport,
    opts: ParseOptions,
) -> Document {
    let xml = match opts.mode {
        ParseMode::Html => false,
        ParseMode::Xml => true,
    };
    parse_parts(&[input], base_url, viewport, opts.scripting_enabled, xml)
}

/// Parse HTML5 input with the default HTML mode.
pub fn parse_html(html: &str, base_url: Url, viewport: Viewport) -> Document {
    parse_parts(&[html], base_url, viewport, true, false)
}

/// Parse input as XML/XHTML regardless of its content.
pub fn parse_xml(xml: &str, base_url: Url, viewport: Viewport) -> Document {
    parse_parts(&[xml], base_url, viewport, true, true)
}

/// Parse one or more HTML UTF-8 slices without concatenating them.
pub fn parse_html_parts_deferred(
    parts: &[&str],
    base_url: Url,
    viewport: Viewport,
    scripting: bool,
) -> Document {
    parse_parts(parts, base_url, viewport, scripting, false)
}

pub fn parse_html_owned_deferred(
    html: String,
    base_url: Url,
    viewport: Viewport,
    scripting: bool,
) -> Document {
    parse_owned(html, base_url, viewport, scripting, false)
}

/// The empty document a parse fills, with its scripting flag and pool reservation.
pub(super) fn parse_document_base(
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
    xml: bool,
    input_bytes: usize,
) -> Document {
    let mut doc = Document::with_base_url(base_url, viewport);
    if xml {
        doc.set_xml(true);
    }
    doc.set_scripting(scripting_enabled);
    reserve_parse_pools(&mut doc, input_bytes);
    doc
}

/// Settle the style elements and the URL target of a freshly parsed document.
pub(super) fn finish_parsed(parsed: Box<Document>) -> Document {
    let mut doc = *parsed;
    doc.settle_style_elements();
    doc.sync_url_target();
    doc
}

/// The HTML parser options every parse uses: keep the BOM, and the scripting flag.
pub(super) fn html_parse_opts(scripting_enabled: bool) -> ParseOpts {
    let mut opts = ParseOpts::default();
    opts.tokenizer.discard_bom = false;
    opts.tree_builder.scripting_enabled = scripting_enabled;
    opts
}

/// The XML parser options every parse uses: keep the BOM.
pub(super) fn xml_parse_opts() -> XmlParseOpts {
    let mut opts = XmlParseOpts::default();
    opts.tokenizer.discard_bom = false;
    opts
}

/// Parse `parts` as HTML or XML, without concatenating them.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn parse_parts(
    parts: &[&str],
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
    xml: bool,
) -> Document {
    let total_bytes: usize = parts.iter().map(|part| part.len()).sum();
    let doc = parse_document_base(base_url, viewport, scripting_enabled, xml, total_bytes);
    let sink = WaveTreeSink::new(Box::new(doc));
    let parsed = if xml {
        feed_str_parts(
            xml5ever::driver::parse_document(sink, xml_parse_opts()),
            parts,
        )
    } else {
        feed_str_parts(
            parse_html_document(sink, html_parse_opts(scripting_enabled)),
            parts,
        )
    };
    finish_parsed(parsed)
}

/// Parse an owned HTML or XML source, releasing it before the styles settle.
fn parse_owned(
    source: String,
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
    xml: bool,
) -> Document {
    let input_bytes = source.len();
    let doc = parse_document_base(base_url, viewport, scripting_enabled, xml, input_bytes);
    let sink = WaveTreeSink::new(Box::new(doc));
    let parsed = if xml {
        feed_owned_html(
            xml5ever::driver::parse_document(sink, xml_parse_opts()),
            source,
        )
    } else {
        feed_owned_html(
            parse_html_document(sink, html_parse_opts(scripting_enabled)),
            source,
        )
    };
    finish_parsed(parsed)
}
/// Parse an HTML fragment in the context of an element and return a detached fragment root.
pub fn parse_fragment(
    doc: &mut Document,
    html: &str,
    context_local: LocalName,
    context_ns: NamespaceId,
    scripting_enabled: bool,
) -> NodeId {
    let fragment = doc.create_node(NodeKind::Document);
    let temp_root = doc.create_node(NodeKind::Document);
    let context_id = doc.create_element(context_local.clone(), context_ns, None);
    let context = WaveHandle {
        id: context_id,
        ns: context_ns.to_markup5ever(),
        local: context_local,
    };
    parse_fragment_in_root(doc, temp_root, context, html, scripting_enabled);
    take_fragment_root(doc, temp_root, fragment);
    doc.remove_node(temp_root);
    doc.remove_node(context_id);
    doc.flush_dirty_controls();
    fragment
}

/// Parse `html` into `target` through the document's scratch root.
pub fn parse_fragment_into(
    doc: &mut Document,
    target: NodeId,
    html: &str,
    context_local: LocalName,
    context_ns: NamespaceId,
    scripting_enabled: bool,
) {
    let root = doc.fragment_scratch_node();
    while let Some(child) = doc.links(root).and_then(|links| links.first_child()) {
        doc.remove_node(child);
    }
    let context = WaveHandle {
        id: root,
        ns: context_ns.to_markup5ever(),
        local: context_local,
    };
    parse_fragment_in_root(doc, root, context, html, scripting_enabled);
    take_fragment_root(doc, root, target);
    while let Some(child) = doc.links(root).and_then(|links| links.first_child()) {
        doc.remove_node(child);
    }
    doc.flush_dirty_controls();
}

/// Parse `html` under `root` with `context` as the fragment context element.
fn parse_fragment_in_root(
    doc: &mut Document,
    root: NodeId,
    context: WaveHandle,
    html: &str,
    scripting_enabled: bool,
) {
    let (sink, restore) = WaveTreeSink::with_root(doc, root);
    let parsed = feed_str(
        parse_html_fragment_for_element(
            sink,
            html_parse_opts(scripting_enabled),
            context,
            scripting_enabled,
            None,
        ),
        html,
    );
    restore.finish(parsed);
}

/// Move the children of the fragment's root element into `target` and drop it.
fn take_fragment_root(doc: &mut Document, root: NodeId, target: NodeId) {
    let Some(root_html) = doc.links(root).and_then(|links| links.first_child()) else {
        return;
    };
    while let Some(child) = doc.links(root_html).and_then(|links| links.first_child()) {
        doc.append_child(target, child);
    }
    doc.remove_node(root_html);
}

fn feed_str<S: TendrilSink<html5ever::tendril::fmt::UTF8>>(sink: S, input: &str) -> S::Output {
    feed_str_parts(sink, &[input])
}

fn feed_str_parts<S: TendrilSink<html5ever::tendril::fmt::UTF8>>(
    mut sink: S,
    parts: &[&str],
) -> S::Output {
    let mut stripped_bom = false;
    feed_parts(&mut sink, parts, &mut stripped_bom);
    sink.finish()
}

/// Feed an owned source and finish. Tendril cannot adopt a String, so the bytes are copied
/// once and the source is released before the parser consumes them.
fn feed_owned_html<S: TendrilSink<html5ever::tendril::fmt::UTF8>>(
    mut sink: S,
    html: String,
) -> S::Output {
    let text = html.strip_prefix('\u{feff}').unwrap_or(html.as_str());
    let tendril = StrTendril::from_slice(text);
    drop(html);
    if !tendril.is_empty() {
        sink.process(tendril);
    }
    sink.finish()
}

/// Feed `parts` to `sink` in pieces of at most [`PARSE_CHUNK_BYTES`] without ending it. Only the
/// first non-empty text loses a leading U+FEFF.
fn feed_parts<S: TendrilSink<html5ever::tendril::fmt::UTF8>>(
    sink: &mut S,
    parts: &[&str],
    stripped_bom: &mut bool,
) {
    for &part in parts {
        if part.is_empty() {
            continue;
        }
        let mut rest = if *stripped_bom {
            part
        } else {
            *stripped_bom = true;
            part.strip_prefix('\u{feff}').unwrap_or(part)
        };
        while !rest.is_empty() {
            let mut end = PARSE_CHUNK_BYTES.min(rest.len());
            while !rest.is_char_boundary(end) {
                end += 1;
            }
            let (chunk, tail) = rest.split_at(end);
            sink.process(StrTendril::from_slice(chunk));
            rest = tail;
        }
    }
}
