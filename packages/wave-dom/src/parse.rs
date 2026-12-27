// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTML5 and XML parsing into a [`Document`].

use std::borrow::Cow;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use html5ever::interface::{Attribute, ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tokenizer::{BufferQueue, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts};
use html5ever::tree_builder::{FastElementSlices, FastTreeSink, TreeBuilder};
use html5ever::{local_name, ns, LocalName, Namespace, ParseOpts, Prefix, QualName, TokenizerResult};
use smallvec::SmallVec;
use servo_arc::Arc as ServoArc;
use style::context::QuirksMode as StyleQuirksMode;
use style::properties::parse_style_attribute as parse_style;
use style::stylesheets::CssRuleType as Rule;
use url::Url;
use xml5ever::driver::XmlParseOpts;

use crate::element::{NamespaceId, ShadowRootMode, ShadowRootOptions};
use crate::{Document, NodeId, NodeKind, Viewport};

const XHTML_NAMESPACE: &[u8] = b"http://www.w3.org/1999/xhtml";
const DOCTYPE: &[u8] = b"<!DOCTYPE";
const PARSE_CHUNK_BYTES: usize = 64 * 1024;
const ATTR_RESERVE_CAP: usize = 64 * 1024;

fn reserve_parse_pools(doc: &mut Document, total_bytes: usize) {
    let hint = (total_bytes / 128).min(ATTR_RESERVE_CAP);
    doc.attr_pool.attrs.reserve(hint);
    doc.attr_pool.classes.reserve(hint / 2);
}

/// Object-safe bridge to a token sink outside this crate.
pub trait CoreTokenHandler {
    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<WaveHandle>;
    fn process_text_slice(&self, text: &str, line_number: u64, known_ascii: bool);
    fn try_pop_end_tag(&self, name_bytes: &[u8]) -> bool;
    fn try_process_fast_start_tag_raw(
        &self,
        name_bytes: &[u8],
        tag_has_upper: bool,
        buf: &[u8],
        attr_spans: &[(u32, u32, u32, u32, bool, bool)],
        all_vals_ascii: bool,
        self_closing: bool,
    ) -> bool;
    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool;
}

impl<T: TokenSink<Handle = WaveHandle>> CoreTokenHandler for T {
    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<WaveHandle> {
        TokenSink::process_token(self, token, line_number)
    }
    fn process_text_slice(&self, text: &str, line_number: u64, known_ascii: bool) {
        TokenSink::process_text_slice(self, text, line_number, known_ascii);
    }
    fn try_pop_end_tag(&self, name_bytes: &[u8]) -> bool {
        TokenSink::try_pop_end_tag(self, name_bytes)
    }
    fn try_process_fast_start_tag_raw(
        &self,
        name_bytes: &[u8],
        tag_has_upper: bool,
        buf: &[u8],
        attr_spans: &[(u32, u32, u32, u32, bool, bool)],
        all_vals_ascii: bool,
        self_closing: bool,
    ) -> bool {
        TokenSink::try_process_fast_start_tag_raw(
            self,
            name_bytes,
            tag_has_upper,
            buf,
            attr_spans,
            all_vals_ascii,
            self_closing,
        )
    }
    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        TokenSink::adjusted_current_node_present_but_not_in_html_namespace(self)
    }
}

/// The one tokenizer instantiation shared by HTML parsing and document scanning.
pub type SharedTokenizer = Tokenizer<SharedSink>;

/// Sink behind `SharedTokenizer`: the tree builder or an external token handler.
pub enum SharedSink {
    Tree(Box<TreeBuilder<WaveHandle, WaveTreeSink>>),
    External(Rc<dyn CoreTokenHandler>),
}

impl SharedSink {
    /// Wraps an external sink so the shared tokenizer can drive it.
    pub fn external(handler: Rc<dyn CoreTokenHandler>) -> Self {
        SharedSink::External(handler)
    }

    fn parse_error(&self, desc: Cow<'static, str>) {
        match self {
            SharedSink::Tree(tb) => tb.sink.parse_error(desc),
            SharedSink::External(handler) => {
                let _ = handler.process_token(Token::ParseError(desc), 0);
            }
        }
    }

    fn finish_tree(self) -> Box<Document> {
        match self {
            SharedSink::Tree(tb) => {
                let tb = *tb;
                tb.sink.finish()
            }
            SharedSink::External(_) => unreachable!("external sink has no document"),
        }
    }
}

/// Creates the shared tokenizer around `sink`.
pub fn shared_tokenizer(sink: SharedSink, opts: TokenizerOpts) -> SharedTokenizer {
    Tokenizer::new(sink, opts)
}

fn intern_fast_name(bytes: &[u8], has_upper: bool) -> Option<LocalName> {
    if !has_upper {
        return std::str::from_utf8(bytes).ok().map(LocalName::from);
    }
    let mut buf = [0u8; 64];
    if bytes.len() > buf.len() {
        return None;
    }
    for (dst, &b) in buf[..bytes.len()].iter_mut().zip(bytes) {
        *dst = b.to_ascii_lowercase();
    }
    let lower = std::str::from_utf8(&buf[..bytes.len()]).ok()?;
    Some(LocalName::from(lower))
}

#[allow(unsafe_code)]
fn tokenizer_buf_str(buf: &[u8]) -> &str {
    // SAFETY: the tokenizer passes a StrTendril's bytes, which are valid UTF-8.
    unsafe { std::str::from_utf8_unchecked(buf) }
}

impl TokenSink for SharedSink {
    type Handle = WaveHandle;

    // The scan ignores line numbers; the tree sink never reads them either.
    const TRACK_LINES: bool = false;
    const USE_RAW_START_TAG: bool = true;

    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<WaveHandle> {
        match self {
            SharedSink::Tree(tb) => TokenSink::process_token(tb.as_ref(), token, line_number),
            SharedSink::External(handler) => handler.process_token(token, line_number),
        }
    }

    fn process_text_slice(&self, text: &str, line_number: u64, known_ascii: bool) {
        match self {
            SharedSink::Tree(tb) => {
                TokenSink::process_text_slice(tb.as_ref(), text, line_number, known_ascii);
            }
            SharedSink::External(handler) => {
                handler.process_text_slice(text, line_number, known_ascii);
            }
        }
    }

    fn try_pop_end_tag(&self, name_bytes: &[u8]) -> bool {
        match self {
            SharedSink::Tree(tb) => TokenSink::try_pop_end_tag(tb.as_ref(), name_bytes),
            SharedSink::External(handler) => handler.try_pop_end_tag(name_bytes),
        }
    }

    fn try_process_fast_start_tag_raw(
        &self,
        name_bytes: &[u8],
        tag_has_upper: bool,
        buf: &[u8],
        attr_spans: &[(u32, u32, u32, u32, bool, bool)],
        all_vals_ascii: bool,
        self_closing: bool,
    ) -> bool {
        match self {
            SharedSink::Tree(tb) => {
                let Some(name) = intern_fast_name(name_bytes, tag_has_upper) else {
                    return false;
                };
                let mut attrs = SmallVec::<[(LocalName, u32, u32); 8]>::new();
                for &(ns, ne, vs, ve, has_upper, _) in attr_spans {
                    let Some(bytes) = buf.get(ns as usize..ne as usize) else {
                        return false;
                    };
                    let Some(local) = intern_fast_name(bytes, has_upper) else {
                        return false;
                    };
                    attrs.push((local, vs, ve));
                }
                let buf_str = tokenizer_buf_str(buf);
                TokenSink::try_process_fast_start_tag(
                    tb.as_ref(),
                    &name,
                    buf_str,
                    &mut attrs,
                    self_closing,
                )
            }
            SharedSink::External(handler) => handler.try_process_fast_start_tag_raw(
                name_bytes,
                tag_has_upper,
                buf,
                attr_spans,
                all_vals_ascii,
                self_closing,
            ),
        }
    }

    fn try_process_fast_start_tag(
        &self,
        name: &LocalName,
        buf: &str,
        attrs: &mut [(LocalName, u32, u32)],
        self_closing: bool,
    ) -> bool {
        match self {
            SharedSink::Tree(tb) => {
                TokenSink::try_process_fast_start_tag(tb.as_ref(), name, buf, attrs, self_closing)
            }
            SharedSink::External(_) => false,
        }
    }

    fn end(&self) {
        if let SharedSink::Tree(tb) = self {
            TokenSink::end(tb.as_ref());
        }
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        match self {
            SharedSink::Tree(tb) => {
                TokenSink::adjusted_current_node_present_but_not_in_html_namespace(tb.as_ref())
            }
            SharedSink::External(handler) => {
                handler.adjusted_current_node_present_but_not_in_html_namespace()
            }
        }
    }
}

struct HtmlParser {
    tokenizer: SharedTokenizer,
    input_buffer: BufferQueue,
}

impl HtmlParser {
    fn loop_until_done(&self) {
        loop {
            if matches!(
                self.tokenizer.feed(&self.input_buffer),
                TokenizerResult::Done
            ) {
                break;
            }
        }
    }
}

impl TendrilSink<html5ever::tendril::fmt::UTF8> for HtmlParser {
    fn process(&mut self, t: StrTendril) {
        self.input_buffer.push_back(t);
        self.loop_until_done();
    }

    fn error(&mut self, desc: Cow<'static, str>) {
        self.tokenizer.sink.parse_error(desc);
    }

    type Output = Box<Document>;

    fn finish(self) -> Self::Output {
        self.loop_until_done();
        assert!(
            self.input_buffer.is_empty(),
            "parser finished with remaining input"
        );
        let HtmlParser { tokenizer, .. } = self;
        tokenizer.end();
        tokenizer.sink.finish_tree()
    }
}

fn parse_html_document(sink: WaveTreeSink, opts: ParseOpts) -> HtmlParser {
    let tb: TreeBuilder<WaveHandle, WaveTreeSink> = TreeBuilder::new(sink, opts.tree_builder);
    let tokenizer = shared_tokenizer(SharedSink::Tree(Box::new(tb)), opts.tokenizer);
    HtmlParser {
        tokenizer,
        input_buffer: BufferQueue::default(),
    }
}

fn parse_html_fragment_for_element(
    sink: WaveTreeSink,
    opts: ParseOpts,
    context_element: WaveHandle,
    context_element_allows_scripting: bool,
    form_element: Option<WaveHandle>,
) -> HtmlParser {
    let tree_builder: TreeBuilder<WaveHandle, WaveTreeSink> =
        TreeBuilder::new_for_fragment(sink, context_element, form_element, opts.tree_builder);
    let tokenizer_options = TokenizerOpts {
        initial_state: Some(
            tree_builder.tokenizer_state_for_context_elem(context_element_allows_scripting),
        ),
        ..opts.tokenizer
    };
    let tokenizer = shared_tokenizer(SharedSink::Tree(Box::new(tree_builder)), tokenizer_options);
    HtmlParser {
        tokenizer,
        input_buffer: BufferQueue::default(),
    }
}

/// Explicit parsing mode for [`parse_with_options`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ParseMode {
    /// Always use the HTML5 parser, regardless of XML declarations or namespaces.
    #[default]
    Html,
    /// Always use the XML parser.
    Xml,
    /// Sniff XHTML inputs and route them to the XML parser, otherwise HTML5.
    AutoSniff,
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
    match opts.mode {
        ParseMode::Html => {
            parse_html_with_scripting(input, base_url, viewport, opts.scripting_enabled)
        }
        ParseMode::Xml => {
            parse_xml_with_scripting(input, base_url, viewport, opts.scripting_enabled)
        }
        ParseMode::AutoSniff => {
            if is_xhtml_document(input) {
                parse_xml_with_scripting(input, base_url, viewport, opts.scripting_enabled)
            } else {
                parse_html_with_scripting(input, base_url, viewport, opts.scripting_enabled)
            }
        }
    }
}

/// Parse HTML5 input with the default HTML mode.
pub fn parse_html(html: &str, base_url: Url, viewport: Viewport) -> Document {
    parse_html_with_scripting(html, base_url, viewport, true)
}

/// Parse input as HTML5 regardless of its content.
pub fn parse_html_only(html: &str, base_url: Url, viewport: Viewport) -> Document {
    parse_html_with_scripting(html, base_url, viewport, true)
}

fn parse_html_with_scripting(
    html: &str,
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
) -> Document {
    parse_html_parts_with_scripting(&[html], base_url, viewport, scripting_enabled)
}

fn parse_html_with_scripting_owned(
    html: String,
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
) -> Document {
    let mut doc = Document::with_base_url(base_url, viewport);
    doc.set_scripting(scripting_enabled);
    reserve_parse_pools(&mut doc, html.len());
    let sink = WaveTreeSink::new(Box::new(doc));
    let mut opts = ParseOpts::default();
    opts.tokenizer.discard_bom = false;
    opts.tree_builder.scripting_enabled = scripting_enabled;
    let mut doc = *feed_owned_html(parse_html_document(sink, opts), html);
    doc.settle_style_elements();
    doc.sync_url_target();
    doc
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn parse_html_parts_with_scripting(
    parts: &[&str],
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
) -> Document {
    let mut doc = Document::with_base_url(base_url, viewport);
    doc.set_scripting(scripting_enabled);
    let total_bytes: usize = parts.iter().map(|part| part.len()).sum();
    reserve_parse_pools(&mut doc, total_bytes);
    let sink = WaveTreeSink::new(Box::new(doc));
    let mut opts = ParseOpts::default();
    opts.tokenizer.discard_bom = false;
    opts.tree_builder.scripting_enabled = scripting_enabled;
    let mut doc = *feed_str_parts(parse_html_document(sink, opts), parts);
    doc.settle_style_elements();
    doc.sync_url_target();
    doc
}

/// Parse input as XML/XHTML regardless of its content.
pub fn parse_xml(xml: &str, base_url: Url, viewport: Viewport) -> Document {
    parse_xml_with_scripting(xml, base_url, viewport, true)
}

fn parse_xml_with_scripting(
    xml: &str,
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
) -> Document {
    parse_xml_parts_with_scripting(&[xml], base_url, viewport, scripting_enabled)
}

fn parse_xml_with_scripting_owned(
    xml: String,
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
) -> Document {
    let mut doc = Document::with_base_url(base_url, viewport);
    doc.set_xml(true);
    doc.set_scripting(scripting_enabled);
    reserve_parse_pools(&mut doc, xml.len());
    let sink = WaveTreeSink::new(Box::new(doc));
    let mut opts = XmlParseOpts::default();
    opts.tokenizer.discard_bom = false;
    let mut doc = *feed_owned_html(xml5ever::driver::parse_document(sink, opts), xml);
    doc.settle_style_elements();
    doc.sync_url_target();
    doc
}

fn parse_xml_parts_with_scripting(
    parts: &[&str],
    base_url: Url,
    viewport: Viewport,
    scripting_enabled: bool,
) -> Document {
    let mut doc = Document::with_base_url(base_url, viewport);
    doc.set_xml(true);
    doc.set_scripting(scripting_enabled);
    let total_bytes: usize = parts.iter().map(|part| part.len()).sum();
    reserve_parse_pools(&mut doc, total_bytes);
    let sink = WaveTreeSink::new(Box::new(doc));
    let mut opts = XmlParseOpts::default();
    opts.tokenizer.discard_bom = false;
    let mut doc = *feed_str_parts(xml5ever::driver::parse_document(sink, opts), parts);
    doc.settle_style_elements();
    doc.sync_url_target();
    doc
}

/// Parse one or more HTML/XHTML UTF-8 slices without concatenating them.
pub fn parse_html_parts_deferred(
    parts: &[&str],
    base_url: Url,
    viewport: Viewport,
    scripting: bool,
) -> Document {
    if is_xhtml_document_parts(parts) {
        parse_xml_parts_with_scripting(parts, base_url, viewport, scripting)
    } else {
        parse_html_parts_with_scripting(parts, base_url, viewport, scripting)
    }
}

pub fn parse_html_owned_deferred(
    html: String,
    base_url: Url,
    viewport: Viewport,
    scripting: bool,
) -> Document {
    if is_xhtml_document(&html) {
        parse_xml_with_scripting_owned(html, base_url, viewport, scripting)
    } else {
        parse_html_with_scripting_owned(html, base_url, viewport, scripting)
    }
}

/// A document parse fed in UTF-8 pieces, so the whole source never has to be in memory at once.
/// A piece may end inside a character: its bytes wait for the next piece, so the parser sees the
/// same text as for the whole source, lossy decoding included.
pub struct ParseStream {
    base_url: Url,
    viewport: Viewport,
    scripting: bool,
    /// The bytes of a character cut at the end of the previous piece.
    carry: Vec<u8>,
    /// Reused buffer for a piece that needs the carried bytes in front of it.
    scratch: Vec<u8>,
    stripped_bom: bool,
    /// Decoded text held while the HTML or XML sniff can still go either way.
    prefix: String,
    parser: Option<StreamParser>,
}

/// The parser the sniff chose once it decided. The parsers are boxed: the XML one is much
/// smaller than the HTML one.
enum StreamParser {
    Html(Box<HtmlParser>),
    Xml(Box<xml5ever::driver::XmlParser<WaveTreeSink>>),
}

impl StreamParser {
    fn process(&mut self, text: StrTendril) {
        match self {
            StreamParser::Html(parser) => parser.process(text),
            StreamParser::Xml(parser) => parser.process(text),
        }
    }

    fn finish(self) -> Document {
        match self {
            StreamParser::Html(parser) => *parser.finish(),
            StreamParser::Xml(parser) => *parser.finish(),
        }
    }
}

impl ParseStream {
    /// Open a parse of a document served from `base_url` in the given viewport.
    pub fn new(base_url: Url, viewport: Viewport, scripting_enabled: bool) -> Self {
        Self {
            base_url,
            viewport,
            scripting: scripting_enabled,
            carry: Vec::new(),
            scratch: Vec::new(),
            stripped_bom: false,
            prefix: String::new(),
            parser: None,
        }
    }

    /// Feed the next bytes of the source, which may end inside a character.
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.carry.is_empty() {
            if let Ok(text) = std::str::from_utf8(bytes) {
                self.push_text(text);
                return;
            }
        }
        let mut buffer = std::mem::take(&mut self.scratch);
        buffer.clear();
        buffer.extend_from_slice(&self.carry);
        buffer.extend_from_slice(bytes);
        self.carry.clear();
        let end = complete_end(&buffer);
        self.carry = buffer[end..].to_vec();
        let complete = &buffer[..end];
        match std::str::from_utf8(complete) {
            Ok(text) => self.push_text(text),
            Err(_) => {
                let text = String::from_utf8_lossy(complete);
                self.push_text(&text);
            }
        }
        self.scratch = buffer;
    }

    /// Finish the parse and return the document.
    pub fn finish(mut self) -> Document {
        if !self.carry.is_empty() {
            let tail = String::from_utf8_lossy(&self.carry).into_owned();
            self.carry.clear();
            self.push_text(&tail);
        }
        let parser = match self.parser.take() {
            Some(parser) => parser,
            None => {
                let is_xml = is_xhtml_document(&self.prefix);
                open_parser(
                    is_xml,
                    self.new_document(is_xml),
                    self.scripting,
                    &self.prefix,
                )
            }
        };
        let mut doc = parser.finish();
        doc.settle_style_elements();
        doc.sync_url_target();
        doc
    }

    fn new_document(&self, is_xml: bool) -> Document {
        let mut doc = Document::with_base_url(self.base_url.clone(), self.viewport);
        doc.set_xml(is_xml);
        doc.set_scripting(self.scripting);
        doc
    }

    /// Drop a leading U+FEFF from the first text, as `feed_parts` does for a whole source.
    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let text = if self.stripped_bom {
            text
        } else {
            self.stripped_bom = true;
            text.strip_prefix('\u{feff}').unwrap_or(text)
        };
        if !text.is_empty() {
            self.feed_decoded(text);
        }
    }

    fn feed_decoded(&mut self, text: &str) {
        if self.process(text) {
            return;
        }
        self.prefix.push_str(text);
        if let Some(is_xml) = is_xhtml_document_prefix(&self.prefix) {
            self.start_parser(is_xml);
        }
    }

    /// Feed `text` to the open parser, or answer false while the sniff has chosen none yet.
    fn process(&mut self, text: &str) -> bool {
        match self.parser.as_mut() {
            Some(parser) => {
                parser.process(StrTendril::from_slice(text));
                true
            }
            None => false,
        }
    }

    /// Open the parser the sniff chose and feed it the text held so far.
    fn start_parser(&mut self, is_xml: bool) {
        let parser = open_parser(
            is_xml,
            self.new_document(is_xml),
            self.scripting,
            &self.prefix,
        );
        self.prefix = String::new();
        self.parser = Some(parser);
    }
}

/// Open a parser for `doc` and feed it `prefix`, the text decoded before the sniff decided.
fn open_parser(is_xml: bool, doc: Document, scripting: bool, prefix: &str) -> StreamParser {
    let sink = WaveTreeSink::new(Box::new(doc));
    let mut stripped_bom = true;
    if is_xml {
        let mut opts = XmlParseOpts::default();
        opts.tokenizer.discard_bom = false;
        let mut parser = xml5ever::driver::parse_document(sink, opts);
        feed_parts(&mut parser, &[prefix], &mut stripped_bom);
        StreamParser::Xml(Box::new(parser))
    } else {
        let mut opts = ParseOpts::default();
        opts.tokenizer.discard_bom = false;
        opts.tree_builder.scripting_enabled = scripting;
        let mut parser = parse_html_document(sink, opts);
        feed_parts(&mut parser, &[prefix], &mut stripped_bom);
        StreamParser::Html(Box::new(parser))
    }
}

/// The length of the part of `bytes` that no later byte can change: a character cut at the end
/// stays out of it and its bytes wait for the next piece.
fn complete_end(bytes: &[u8]) -> usize {
    let len = bytes.len();
    let mut continuation = 0usize;
    while continuation < 3 && continuation < len && bytes[len - 1 - continuation] & 0xC0 == 0x80 {
        continuation += 1;
    }
    let start = len - continuation;
    let Some(&lead) = start.checked_sub(1).and_then(|index| bytes.get(index)) else {
        return len;
    };
    let needed = match lead {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return len,
    };
    if needed > continuation + 1 {
        start - 1
    } else {
        len
    }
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
    let context_handle = WaveHandle {
        id: context_id,
        ns: context_ns.to_markup5ever(),
        local: context_local,
    };
    {
        let (sink, restore) = WaveTreeSink::with_root(doc, temp_root);
        let mut opts = ParseOpts::default();
        opts.tokenizer.discard_bom = false;
        opts.tree_builder.scripting_enabled = scripting_enabled;
        let parsed = feed_str(
            parse_html_fragment_for_element(sink, opts, context_handle, scripting_enabled, None),
            html,
        );
        restore.finish(parsed);
    }
    let root_html = doc.links(temp_root).and_then(|links| links.first_child());
    if let Some(root_html) = root_html {
        while let Some(child) = doc.links(root_html).and_then(|links| links.first_child()) {
            doc.append_child(fragment, child);
        }
        doc.remove_node(root_html);
    }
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
    let context_handle = WaveHandle {
        id: root,
        ns: context_ns.to_markup5ever(),
        local: context_local,
    };
    {
        let (sink, restore) = WaveTreeSink::with_root(doc, root);
        let mut opts = ParseOpts::default();
        opts.tokenizer.discard_bom = false;
        opts.tree_builder.scripting_enabled = scripting_enabled;
        let parsed = feed_str(
            parse_html_fragment_for_element(sink, opts, context_handle, scripting_enabled, None),
            html,
        );
        restore.finish(parsed);
    }
    let root_html = doc.links(root).and_then(|links| links.first_child());
    if let Some(root_html) = root_html {
        while let Some(child) = doc.links(root_html).and_then(|links| links.first_child()) {
            doc.append_child(target, child);
        }
        doc.remove_node(root_html);
    }
    while let Some(child) = doc.links(root).and_then(|links| links.first_child()) {
        doc.remove_node(child);
    }
    doc.flush_dirty_controls();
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

/// Set when the sniff reads past the end of its input.
type RanOut = Cell<bool>;

fn starts_with_or_ran_out(bytes: &[u8], literal: &[u8], ran_out: &RanOut) -> bool {
    if bytes.len() < literal.len() && literal.starts_with(bytes) {
        ran_out.set(true);
    }
    bytes.starts_with(literal)
}

fn contains_xhtml_marker(source: &[u8]) -> bool {
    source
        .windows(5)
        .any(|window| window == b"XHTML" || window == b"xhtml")
}

fn doctype_info(source: &[u8], ran_out: &RanOut) -> Option<(usize, bool)> {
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
        if starts_with_or_ran_out(&source[i..], b"<!--", ran_out) {
            mentions_xhtml |= contains_xhtml_marker(&source[segment_start..i]);
            i = skip_past(source, i + 4, b"-->", ran_out)?;
            segment_start = i;
            continue;
        }
        if starts_with_or_ran_out(&source[i..], b"<?", ran_out) {
            mentions_xhtml |= contains_xhtml_marker(&source[segment_start..i]);
            i = skip_past(source, i + 2, b"?>", ran_out)?;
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
    ran_out.set(true);
    None
}

fn is_xml_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn skip_xml_whitespace(bytes: &[u8], mut i: usize, ran_out: &RanOut) -> usize {
    while bytes.get(i).is_some_and(|byte| is_xml_whitespace(*byte)) {
        i += 1;
    }
    if i >= bytes.len() {
        ran_out.set(true);
    }
    i
}

fn skip_past(bytes: &[u8], from: usize, terminator: &[u8], ran_out: &RanOut) -> Option<usize> {
    let end = bytes.get(from..).and_then(|rest| {
        rest.windows(terminator.len())
            .position(|window| window == terminator)
    });
    let Some(end) = end else {
        ran_out.set(true);
        return None;
    };
    Some(from + end + terminator.len())
}

fn find_html_root_tag<'a>(source: &'a str, start: usize, ran_out: &RanOut) -> Option<&'a str> {
    let bytes = source.as_bytes();
    let tag_start = skip_prolog_misc(source, start, ran_out)?;
    if bytes.get(tag_start) != Some(&b'<') {
        return None;
    }
    let name_start = tag_start + 1;
    let mut name_end = name_start;
    while bytes
        .get(name_end)
        .is_some_and(|byte| !is_xml_whitespace(*byte) && !matches!(byte, b'/' | b'>'))
    {
        name_end += 1;
    }
    if name_end == bytes.len() {
        ran_out.set(true);
    }
    if !bytes[name_start..name_end].eq_ignore_ascii_case(b"html") {
        return None;
    }
    let mut quote = None;
    for (i, &byte) in bytes.iter().enumerate().skip(name_end) {
        if let Some(quote_char) = quote {
            if byte == quote_char {
                quote = None;
            }
        } else {
            match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return Some(&source[tag_start..i + 1]),
                _ => {}
            }
        }
    }
    ran_out.set(true);
    None
}

fn html_root_tag_has_xhtml_namespace(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    let mut i = 5;
    let ran_out = &RanOut::new(false);
    while i < bytes.len() {
        i = skip_xml_whitespace(bytes, i, ran_out);
        if matches!(bytes.get(i), Some(b'>' | b'/')) {
            i += 1;
            continue;
        }
        let name_start = i;
        while bytes
            .get(i)
            .is_some_and(|byte| !is_xml_whitespace(*byte) && !matches!(byte, b'=' | b'/' | b'>'))
        {
            i += 1;
        }
        if name_start == i {
            return false;
        }
        let name = &bytes[name_start..i];
        i = skip_xml_whitespace(bytes, i, ran_out);
        let mut value = None;
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            i = skip_xml_whitespace(bytes, i, ran_out);
            let Some(&quote @ (b'"' | b'\'')) = bytes.get(i) else {
                return false;
            };
            i += 1;
            let value_start = i;
            while bytes.get(i).is_some_and(|byte| *byte != quote) {
                i += 1;
            }
            if bytes.get(i) != Some(&quote) {
                return false;
            }
            value = Some(&bytes[value_start..i]);
            i += 1;
        }
        if name == b"xmlns" && value == Some(XHTML_NAMESPACE) {
            return true;
        }
    }
    false
}

fn root_element_has_xhtml_namespace(source: &str, start: usize, ran_out: &RanOut) -> bool {
    find_html_root_tag(source, start, ran_out).is_some_and(html_root_tag_has_xhtml_namespace)
}

fn skip_prolog_misc(source: &str, mut i: usize, ran_out: &RanOut) -> Option<usize> {
    let bytes = source.as_bytes();
    loop {
        i = skip_xml_whitespace(bytes, i, ran_out);
        let rest = bytes.get(i..)?;
        if starts_with_or_ran_out(rest, b"<!--", ran_out) {
            i = skip_past(bytes, i + 4, b"-->", ran_out)?;
        } else if starts_with_or_ran_out(rest, b"<?", ran_out) {
            i = skip_past(bytes, i + 2, b"?>", ran_out)?;
        } else {
            return Some(i);
        }
    }
}

/// Whether the source should use the XML parser based on its XML declaration,
/// doctype text, or the default namespace on its root `<html>` tag.
pub fn is_xhtml_document(html: &str) -> bool {
    sniff_xhtml_with_ran_out(html, &RanOut::new(false))
}

/// [`is_xhtml_document`] for every document starting with `prefix`, or `None`
/// while the answer could still depend on what follows it.
pub fn is_xhtml_document_prefix(prefix: &str) -> Option<bool> {
    let ran_out = RanOut::new(false);
    let is_xhtml = sniff_xhtml_with_ran_out(prefix, &ran_out);
    (!ran_out.get()).then_some(is_xhtml)
}

/// Legacy alias for [`is_xhtml_document`].
pub fn sniff_xhtml(input: &str) -> bool {
    is_xhtml_document(input)
}

fn starts_with_xml_declaration(bytes: &[u8], ran_out: &RanOut) -> bool {
    if !starts_with_or_ran_out(bytes, b"<?xml", ran_out) {
        return false;
    }
    let Some(&next) = bytes.get(5) else {
        ran_out.set(true);
        return false;
    };
    next.is_ascii_whitespace() || next == b'?'
}

fn sniff_xhtml_with_ran_out(html: &str, ran_out: &RanOut) -> bool {
    if html.is_empty() {
        ran_out.set(true);
    }
    let html = html.strip_prefix('\u{feff}').unwrap_or(html);
    let bytes = html.as_bytes();
    if starts_with_xml_declaration(bytes, ran_out) {
        return true;
    }
    let Some(prolog_start) = skip_prolog_misc(html, 0, ran_out) else {
        return false;
    };
    if !starts_with_or_ran_out(&bytes[prolog_start..], DOCTYPE, ran_out) {
        return root_element_has_xhtml_namespace(html, prolog_start, ran_out);
    }
    let Some((doctype_end, mentions_xhtml)) = doctype_info(&bytes[prolog_start..], ran_out) else {
        return false;
    };
    let root_search_start = prolog_start + doctype_end;
    let root_on_doctype_line = skip_prolog_misc(html, root_search_start, ran_out)
        .is_some_and(|root_start| !html[root_search_start..root_start].contains('\n'));
    mentions_xhtml
        || (root_on_doctype_line
            && root_element_has_xhtml_namespace(html, root_search_start, ran_out))
}

fn is_xhtml_document_parts(parts: &[&str]) -> bool {
    let mut non_empty = parts.iter().copied().filter(|s| !s.is_empty());
    let Some(first) = non_empty.next() else {
        return false;
    };
    if non_empty.next().is_none() {
        return is_xhtml_document(first);
    }
    if let Some(decided) = is_xhtml_document_prefix(first) {
        return decided;
    }
    let mut prefix = String::new();
    for &part in parts {
        prefix.push_str(part);
        if let Some(decided) = is_xhtml_document_prefix(&prefix) {
            return decided;
        }
    }
    is_xhtml_document(&prefix)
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

/// `html5ever` and `xml5ever` tree sink writing directly into a [`Document`]. One concrete type
/// serves document and fragment parses so the parser is monomorphized once.
pub struct WaveTreeSink {
    doc: Rc<RefCell<Option<Box<Document>>>>,
    root_override: Option<NodeId>,
    declarative_templates: RefCell<Vec<NodeId>>,
    has_templates: Cell<bool>,
}

impl WaveTreeSink {
    /// Create a sink holding `doc` for the duration of parsing.
    pub fn new(doc: Box<Document>) -> Self {
        Self {
            doc: Rc::new(RefCell::new(Some(doc))),
            root_override: None,
            declarative_templates: RefCell::new(Vec::new()),
            has_templates: Cell::new(false),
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
        };
        (sink, restore)
    }

    fn doc(&self) -> SinkDocRef<'_> {
        SinkDocRef(self.doc.borrow_mut())
    }

    fn doc_ref(&self) -> SinkDocShared<'_> {
        SinkDocShared(self.doc.borrow())
    }
}

fn map_quirks_mode(mode: QuirksMode) -> StyleQuirksMode {
    match mode {
        QuirksMode::Quirks => StyleQuirksMode::Quirks,
        QuirksMode::LimitedQuirks => StyleQuirksMode::LimitedQuirks,
        QuirksMode::NoQuirks => StyleQuirksMode::NoQuirks,
    }
}

struct ParsedAttrName {
    local: LocalName,
    ns: NamespaceId,
    prefix: Option<Prefix>,
    m5_ns: Namespace,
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

fn style_attr_needs_eager_parse(style: &str) -> bool {
    let bytes = style.as_bytes();
    if bytes.contains(&b'\\') {
        return true;
    }
    for (i, &b) in bytes.iter().enumerate() {
        let lo = b | 0x20;
        if lo == b'u'
            && bytes
                .get(i + 1..i + 3)
                .is_some_and(|rest| rest.eq_ignore_ascii_case(b"rl"))
        {
            return true;
        }
        if lo == b'i'
            && bytes
                .get(i + 1..i + 5)
                .is_some_and(|rest| rest.eq_ignore_ascii_case(b"mage"))
        {
            return true;
        }
    }
    false
}

fn set_attr_with_style(
    doc: &mut Document,
    node: NodeId,
    name: ParsedAttrName,
    value: &str,
    fresh: bool,
) {
    let is_style = name.ns == NamespaceId::None && name.local == local_name!("style");
    if fresh {
        let slot = doc.push_fresh_attr(node, name.local, name.ns, name.prefix, value);
        if name.ns == NamespaceId::Custom {
            doc.attr_pool.set_custom_attr_ns(slot, name.m5_ns);
        }
    } else if name.ns == NamespaceId::Custom {
        doc.set_attr_with_custom_ns(
            node,
            name.local,
            name.ns,
            name.prefix,
            Some(&name.m5_ns),
            value,
        );
    } else {
        doc.set_attr(node, name.local, name.ns, name.prefix, value);
    }
    if is_style && style_attr_needs_eager_parse(value) {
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
    let parsed = ParsedAttrName::from_qual(name);
    set_attr_with_style(doc, node, parsed, &value, true);
}

fn has_exact_attr(doc: &Document, node: NodeId, name: &QualName) -> bool {
    let ns = NamespaceId::from_markup5ever(&name.ns);
    let Some(el) = doc.element(node) else {
        return false;
    };
    let start = el.attr_start as usize;
    let len = el.attr_len() as usize;
    doc.attr_pool.attrs[start..start + len]
        .iter()
        .enumerate()
        .any(|(rel, attr)| {
            if attr.local != name.local || attr.ns != ns {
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

fn merge_text(doc: &mut Document, node: NodeId, text: &str) -> bool {
    let is_text = doc
        .links(node)
        .is_some_and(|links| links.kind == NodeKind::Text);
    !text.is_empty() && is_text && doc.append_fresh_text_in_place(node, text)
}

fn append_text(doc: &mut Document, parent: NodeId, text: &str) {
    if text.is_empty() {
        return;
    }
    let last = doc.last_child(parent);
    if last.is_some_and(|id| merge_text(doc, id, text)) {
        return;
    }
    let node = doc.create_text(text);
    doc.append_fresh_child(parent, node);
}

fn insert_text_before(doc: &mut Document, sibling: NodeId, text: &str) {
    if text.is_empty() {
        return;
    }
    let prev = doc.prev_sibling(sibling);
    if prev.is_some_and(|id| merge_text(doc, id, text)) {
        return;
    }
    let node = doc.create_text(text);
    doc.insert_fresh_before(sibling, node);
}

fn finish_style(doc: &mut Document, node: NodeId) {
    let is_style = doc
        .element(node)
        .is_some_and(|el| el.ns.is_html() && el.local_name == local_name!("style"));
    if !is_style {
        return;
    }
    doc.update_style_element(node);
}

fn declarative_shadow_mode_from_attrs(attrs: &[Attribute]) -> Option<ShadowRootMode> {
    let attr = attrs
        .iter()
        .find(|attr| attr.name.local == local_name!("shadowrootmode"))?;
    shadow_mode_from_value(attr.value.as_ref())
}

fn shadow_mode_from_value(value: &str) -> Option<ShadowRootMode> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("open") {
        Some(ShadowRootMode::Open)
    } else if value.eq_ignore_ascii_case("closed") {
        Some(ShadowRootMode::Closed)
    } else {
        None
    }
}

fn declarative_shadow_mode_for_element(doc: &Document, node: NodeId) -> Option<ShadowRootMode> {
    let value = doc.attr(node, &local_name!("shadowrootmode"))?;
    shadow_mode_from_value(value)
}

fn declared_shadow_options(has_attr: impl Fn(&LocalName) -> bool) -> ShadowRootOptions {
    ShadowRootOptions {
        delegates_focus: has_attr(&local_name!("shadowrootdelegatesfocus")),
        serializable: has_attr(&local_name!("shadowrootserializable")),
        clonable: has_attr(&local_name!("shadowrootclonable")),
    }
}

fn try_attach_declarative_shadow(doc: &mut Document, node: NodeId, parent: NodeId) -> bool {
    let Some(mode) = declarative_shadow_mode_for_element(doc, node) else {
        return false;
    };
    let options = declared_shadow_options(|name| doc.attr(node, name).is_some());
    let Some(shadow) = doc.attach_shadow(parent, mode) else {
        return false;
    };
    doc.set_shadow_root_options(shadow, options);
    if let Some(contents) = doc.element(node).and_then(|el| el.template_contents()) {
        while let Some(child) = doc.links(contents).and_then(|links| links.first_child()) {
            doc.append_child(shadow, child);
        }
        doc.set_template_contents(node, None);
        doc.remove_node(contents);
    }
    doc.remove_node(node);
    true
}

fn attach_pending_declarative_shadows(doc: &mut Document) {
    let mut stack = vec![doc.root()];
    let mut templates = Vec::new();
    while let Some(id) = stack.pop() {
        let Some(links) = doc.links(id).cloned() else {
            continue;
        };
        if links.kind == NodeKind::Element
            && doc
                .element(id)
                .is_some_and(|el| el.ns.is_html() && el.local_name == local_name!("template"))
        {
            templates.push(id);
        }
        let mut child = links.first_child();
        while let Some(child_id) = child {
            child = doc.links(child_id).and_then(|links| links.next_sibling);
            stack.push(child_id);
        }
    }
    for template in templates {
        let Some(links) = doc.links(template).cloned() else {
            continue;
        };
        let Some(parent) = links.parent else {
            continue;
        };
        let Some(mode) = declarative_shadow_mode_for_element(doc, template) else {
            continue;
        };
        let options = declared_shadow_options(|name| doc.attr(template, name).is_some());
        let Some(shadow) = doc.attach_shadow(parent, mode) else {
            continue;
        };
        doc.set_shadow_root_options(shadow, options);
        if let Some(contents) = doc.element(template).and_then(|el| el.template_contents()) {
            while let Some(child) = doc.links(contents).and_then(|links| links.first_child()) {
                doc.append_child(shadow, child);
            }
            doc.set_template_contents(template, None);
            doc.remove_node(contents);
        }
        doc.remove_node(template);
    }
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
        let id = doc.create_element(local.clone(), ns, name.prefix);
        if ns == NamespaceId::Custom {
            doc.set_element_custom_namespace(id, m5_ns);
        }
        for attr in attrs {
            apply_attr(doc, id, attr);
        }
        if flags.template {
            self.has_templates.set(true);
            let contents = doc.create_node(NodeKind::Document);
            doc.set_template_contents(id, Some(contents));
        }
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
                let mut guard = self.doc();
                let doc = &mut **guard;
                let fresh = doc
                    .links(node.id)
                    .is_some_and(|links| links.parent.is_none());
                if fresh {
                    doc.append_fresh_child(parent.id, node.id);
                } else {
                    doc.append_child(parent.id, node.id);
                }
            }
            NodeOrText::AppendText(text) => append_text(&mut self.doc(), parent.id, &text),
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
        if links.kind == NodeKind::Element && !doc.is_xml() {
            let is_template = doc
                .element(node.id)
                .is_some_and(|el| el.ns.is_html() && el.local_name == local_name!("template"));
            if is_template
                && self.root_override.is_none()
                && doc.scripting()
                && links
                    .parent
                    .is_some_and(|parent| try_attach_declarative_shadow(doc, node.id, parent))
            {
                return;
            }
            if is_template && links.parent.is_none() {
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
        doc.finish_control_parse(node.id);
        if doc.is_html_tag(node.id, &local_name!("option")) {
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
        match new_node {
            NodeOrText::AppendNode(node) => {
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
                insert_text_before(doc, sibling.id, &text);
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
    fn append_text_slice(&self, parent: &Self::Handle, text: &str, _known_ascii: bool) {
        append_text(&mut self.doc(), parent.id, text);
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
            let id = doc.create_element(name.clone(), NamespaceId::Html, None);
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
            doc.append_fresh_child(parent.id, id);
            id
        };
        WaveHandle {
            id,
            ns: ns!(html),
            local: name.clone(),
        }
    }
}

fn on_option_closed(doc: &mut Document, option: NodeId) {
    if !doc.has_selectedcontent_elements() {
        return;
    }
    let Some(select) = crate::select_ancestor(doc, option) else {
        return;
    };
    if doc.attr(select, &local_name!("multiple")).is_some() {
        return;
    }
    let explicit = doc.attr(option, &local_name!("selected")).is_some();
    let disabled = doc.attr(option, &local_name!("disabled")).is_some()
        || crate::control_disabled_by_ancestor(doc, option);
    let current = doc
        .element(select)
        .and_then(|el| el.rare())
        .and_then(|rare| rare.selected_option);
    let new_selected = if explicit || (current.is_none() && !disabled) {
        Some(option)
    } else {
        current
    };
    if new_selected != current {
        if let Some(el) = doc.element_mut(select) {
            let rare = el.ensure_rare();
            rare.selected_option = new_selected;
            rare.select_has_selection = new_selected.is_some();
        }
        sync_selectedcontent(doc, select, new_selected);
    } else if current == Some(option) {
        sync_selectedcontent(doc, select, Some(option));
    }
}

fn collect_selectedcontents(doc: &Document, select: NodeId) -> Vec<NodeId> {
    let mut targets = Vec::new();
    let mut stack = Vec::new();
    let mut child = doc.last_child(select);
    while let Some(id) = child {
        stack.push(id);
        child = doc.prev_sibling(id);
    }
    while let Some(id) = stack.pop() {
        let Some(el) = doc.element(id) else {
            continue;
        };
        let is_html = el.ns.is_html();
        if is_html && el.local_name == local_name!("selectedcontent") {
            targets.push(id);
            continue;
        }
        if is_html && el.local_name == local_name!("select") {
            continue;
        }
        let mut child = doc.last_child(id);
        while let Some(child_id) = child {
            stack.push(child_id);
            child = doc.prev_sibling(child_id);
        }
    }
    targets
}

pub(crate) fn subtree_contains_selectedcontent(doc: &Document, root: NodeId) -> bool {
    let Some(root_el) = doc.element(root) else {
        return false;
    };
    if root_el.ns.is_html() {
        if root_el.local_name == local_name!("selectedcontent") {
            return true;
        }
        if root_el.local_name == local_name!("select") {
            return false;
        }
    }
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let mut child = doc.links(id).and_then(|links| links.first_child());
        while let Some(child_id) = child {
            child = doc.links(child_id).and_then(|links| links.next_sibling);
            let Some(el) = doc.element(child_id) else {
                continue;
            };
            if el.ns.is_html() {
                if el.local_name == local_name!("selectedcontent") {
                    return true;
                }
                if el.local_name == local_name!("select") {
                    continue;
                }
            }
            stack.push(child_id);
        }
    }
    false
}

pub(crate) fn sync_selectedcontent(doc: &mut Document, select: NodeId, selected: Option<NodeId>) {
    if !doc.has_selectedcontent_elements() {
        return;
    }
    let targets = collect_selectedcontents(doc, select);
    if targets.is_empty() {
        return;
    }
    let multiple = doc.attr(select, &local_name!("multiple")).is_some();
    let option = if multiple {
        None
    } else {
        selected.filter(|&id| doc.links(id).is_some())
    };
    for content in targets {
        while let Some(child) = doc.links(content).and_then(|links| links.first_child()) {
            doc.remove_node(child);
        }
        if let Some(option) = option {
            let mut children = Vec::new();
            let mut child = doc.links(option).and_then(|links| links.first_child());
            while let Some(id) = child {
                children.push(id);
                child = doc.links(id).and_then(|links| links.next_sibling);
            }
            for child in children {
                if let Some(cloned) = clone_node(doc, child) {
                    doc.append_fresh_child(content, cloned);
                }
            }
        }
        doc.mark_node_dirty(content, true, true);
        doc.mark_style_change_at(content);
        doc.sync_url_target_after_move(content);
    }
}

fn clone_skips_element(el: &crate::element::ElementData) -> bool {
    el.ns.is_html()
        && matches!(
            &*el.local_name,
            "script" | "frame" | "iframe" | "embed" | "object"
        )
}

fn clone_node(doc: &mut Document, root: NodeId) -> Option<NodeId> {
    let root_clone = clone_shallow(doc, root)?;
    let mut stack = vec![(root, root_clone)];
    while let Some((source, target)) = stack.pop() {
        push_clone_containers(doc, source, target, &mut stack);
        let mut child = doc.links(source).and_then(|links| links.first_child());
        while let Some(child_id) = child {
            child = doc.links(child_id).and_then(|links| links.next_sibling);
            let Some(cloned) = clone_shallow(doc, child_id) else {
                continue;
            };
            doc.append_fresh_child(target, cloned);
            let has_children = doc
                .links(child_id)
                .is_some_and(|links| links.first_child().is_some());
            let has_containers = doc
                .element(child_id)
                .is_some_and(|el| el.template_contents().is_some() || el.shadow_root().is_some());
            if has_children || has_containers {
                stack.push((child_id, cloned));
            }
        }
    }
    Some(root_clone)
}

fn clone_shallow(doc: &mut Document, node: NodeId) -> Option<NodeId> {
    let kind = doc.links(node)?.kind;
    match kind {
        NodeKind::Text => {
            let text = doc.text(node)?.to_owned();
            Some(doc.create_text(&text))
        }
        NodeKind::Comment => {
            let text = doc.text(node)?.to_owned();
            Some(doc.create_comment(&text))
        }
        NodeKind::Element => clone_element_shallow(doc, node),
        _ => None,
    }
}

fn clone_element_shallow(doc: &mut Document, node: NodeId) -> Option<NodeId> {
    let (local, ns, prefix, custom_ns, attrs) = {
        let el = doc.element(node)?;
        if clone_skips_element(el) {
            return None;
        }
        let local = el.local_name.clone();
        let ns = el.ns;
        let prefix = el.prefix().cloned();
        let custom_ns = el.custom_namespace().cloned();
        let start = el.attr_start as usize;
        let len = el.attr_len() as usize;
        let mut attrs = Vec::with_capacity(len);
        for rel in 0..len {
            let slot = (start + rel) as u32;
            let entry = &doc.attr_pool.attrs[start + rel];
            attrs.push((
                entry.local.clone(),
                entry.ns,
                doc.attr_pool.prefix(slot).cloned(),
                doc.attr_pool.custom_attr_ns(slot).cloned(),
                doc.strings.get(entry.value).to_owned(),
            ));
        }
        (local, ns, prefix, custom_ns, attrs)
    };
    let clone = doc.create_element(local, ns, prefix);
    if ns == NamespaceId::Custom {
        if let Some(custom_ns) = custom_ns {
            doc.set_element_custom_namespace(clone, custom_ns);
        }
    }
    for (local, attr_ns, prefix, custom_ns, value) in attrs {
        if attr_ns == NamespaceId::Custom {
            doc.set_attr_with_custom_ns(clone, local, attr_ns, prefix, custom_ns.as_ref(), &value);
        } else {
            doc.set_attr(clone, local, attr_ns, prefix, &value);
        }
    }
    Some(clone)
}

fn push_clone_containers(
    doc: &mut Document,
    source: NodeId,
    target: NodeId,
    stack: &mut Vec<(NodeId, NodeId)>,
) {
    let (template_contents, shadow) = {
        let Some(el) = doc.element(source) else {
            return;
        };
        let template_contents = if el.ns.is_html() && el.local_name == local_name!("template") {
            el.template_contents()
        } else {
            None
        };
        (template_contents, el.shadow_root())
    };
    if let Some(contents) = template_contents {
        if doc.links(contents).map(|links| links.kind) == Some(NodeKind::Document) {
            let clone_contents = doc.create_node(NodeKind::Document);
            doc.set_template_contents(target, Some(clone_contents));
            stack.push((contents, clone_contents));
        }
    }
    let Some(shadow) = shadow else {
        return;
    };
    let Some((mode, options)) = doc
        .shadow_root_data(shadow)
        .map(|data| (data.mode, data.options))
    else {
        return;
    };
    if !options.clonable {
        return;
    }
    if let Some(clone_shadow) = doc.attach_shadow(target, mode) {
        doc.set_shadow_root_options(clone_shadow, options);
        stack.push((shadow, clone_shadow));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse_html, parse_html_only, parse_with_options, parse_xml, sniff_xhtml, ParseMode,
        ParseOptions, WaveTreeSink,
    };
    use crate::element::{NamespaceId, ShadowRootOptions};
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
            let mut child = doc.links(id).and_then(|l| l.first_child());
            while let Some(child_id) = child {
                stack.push(child_id);
                child = doc.links(child_id).and_then(|l| l.next_sibling);
            }
        }
        None
    }

    fn first_child(doc: &Document, node: NodeId) -> NodeId {
        doc.links(node)
            .and_then(|l| l.first_child())
            .expect("node has a child")
    }

    #[test]
    fn parses_html5_document_with_style_attributes_and_doctype() {
        let html = "<!doctype html><html><head><style>div { color: red; }</style></head>\
                    <body><div id=\"a\" class=\"x y\" style=\"width:10px\">hello</div></body></html>";
        let mut doc = parse(html);
        assert!(!doc.is_xml());
        assert_eq!(doc.quirks_mode(), StyleQuirksMode::NoQuirks);
        let doctype = doc.doctype_node().expect("doctype node exists");
        assert_eq!(
            doc.doctype_info(doctype).map(|d| d.name.as_str()),
            Some("html")
        );
        assert_eq!(doc.author_stylesheets.len(), 1);
        let div = find_element(&doc, "div").expect("div exists");
        let el = doc.element(div).expect("element data");
        assert_eq!(el.classes(doc.attr_pool()).len(), 2);
        assert!(el.inline_style().is_none());
        assert_eq!(doc.attr(div, &local_name!("style")), Some("width:10px"));
        doc.resolve_styles();
        let el = doc.element(div).expect("element data");
        assert!(el.inline_style().is_some());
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
        assert_eq!(doc.links(template).and_then(|l| l.first_child()), None);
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
        let xhtml_input =
            format!("<?xml version=\"1.0\"?><html xmlns=\"{NS}\"><body><p>hi</p></body></html>");
        let xhtml = parse_with_options(
            &xhtml_input,
            base_url(),
            Viewport::default(),
            ParseOptions {
                mode: ParseMode::AutoSniff,
                ..ParseOptions::default()
            },
        );
        assert!(xhtml.is_xml());
        let forced_html = parse_with_options(
            &xhtml_input,
            base_url(),
            Viewport::default(),
            ParseOptions::default(),
        );
        assert!(!forced_html.is_xml());
        assert!(!parse_html(&xhtml_input, base_url(), Viewport::default()).is_xml());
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
    fn html_mode_never_sniffs_xml_and_respects_scripting_flag() {
        let xml_input =
            format!("<?xml version=\"1.0\"?><html xmlns=\"{NS}\"><body><p>hi</p></body></html>");
        let html = parse_with_options(
            &xml_input,
            base_url(),
            Viewport::default(),
            ParseOptions::default(),
        );
        assert!(!html.is_xml());
        let p = find_element(&html, "p").expect("p exists");
        assert_eq!(html.text(first_child(&html, p)), Some("hi"));

        let no_script = parse_with_options(
            "<!doctype html><html><body><noscript><div id=\"ns\"></div></noscript></body></html>",
            base_url(),
            Viewport::default(),
            ParseOptions {
                mode: ParseMode::Html,
                scripting_enabled: false,
            },
        );
        assert!(find_by_id(&no_script, "div", "ns").is_some());
        let scripted = parse_with_options(
            "<!doctype html><html><body><noscript><div id=\"ns\"></div></noscript></body></html>",
            base_url(),
            Viewport::default(),
            ParseOptions::default(),
        );
        assert!(find_by_id(&scripted, "div", "ns").is_none());
    }

    #[test]
    fn fragment_parsing_uses_context_element_rules() {
        let mut doc = Document::new();
        let table = doc.create_element(LocalName::from("table"), NamespaceId::Html, None);
        let frag = doc.parse_fragment(
            "<tr><td>x",
            LocalName::from("table"),
            NamespaceId::Html,
            true,
        );
        assert_eq!(doc.links(frag).map(|l| l.kind), Some(NodeKind::Document));
        let html = doc.outer_html(frag);
        assert!(
            html.contains("<tbody><tr><td>x</td></tr></tbody>"),
            "{html}"
        );
        assert!(doc.links(table).is_some());
    }

    #[test]
    fn declarative_shadow_root_moves_template_contents_into_shadow() {
        let doc = parse(
            "<!doctype html><html><body>\
             <div id=\"host\"><template shadowrootmode=\"open\">\
             <span id=\"inner\">hi</span></template></div>\
             </body></html>",
        );
        let host = find_by_id(&doc, "div", "host").expect("host exists");
        let shadow = doc
            .element(host)
            .and_then(|el| el.shadow_root())
            .expect("shadow root attached");
        assert!(find_element(&doc, "template").is_none());
        assert_eq!(doc.links(host).and_then(|l| l.first_child()), None);
        let inner = doc
            .links(shadow)
            .and_then(|links| links.first_child())
            .expect("shadow child exists");
        assert_eq!(doc.attr(inner, &local_name!("id")), Some("inner"));
        assert_eq!(doc.links(inner).and_then(|l| l.parent), Some(shadow));
    }

    #[test]
    fn declarative_shadow_root_keeps_its_declared_options() {
        let doc = parse(
            "<!doctype html><html><body>\
             <div id=\"all\"><template shadowrootmode=\"open\" shadowrootdelegatesfocus \
             shadowrootserializable shadowrootclonable></template></div>\
             <div id=\"none\"><template shadowrootmode=\"open\"></template></div>\
             </body></html>",
        );
        let options = |id: &str| {
            let host = find_by_id(&doc, "div", id).expect("host exists");
            let shadow = doc
                .element(host)
                .and_then(|el| el.shadow_root())
                .expect("shadow root attached");
            doc.shadow_root_data(shadow).expect("shadow data").options
        };
        assert_eq!(
            options("all"),
            ShadowRootOptions {
                delegates_focus: true,
                serializable: true,
                clonable: true,
            }
        );
        assert_eq!(options("none"), ShadowRootOptions::default());
    }

    fn find_by_id(doc: &Document, name: &str, id: &str) -> Option<NodeId> {
        let mut stack = vec![doc.root()];
        while let Some(node) = stack.pop() {
            if doc.element(node).is_some_and(|el| &*el.local_name == name)
                && doc.attr(node, &local_name!("id")) == Some(id)
            {
                return Some(node);
            }
            let mut child = doc.last_child(node);
            while let Some(child_id) = child {
                stack.push(child_id);
                child = doc.prev_sibling(child_id);
            }
        }
        None
    }

    #[test]
    fn style_type_media_owner_and_tree_order_lifecycle() {
        use style::color::AbsoluteColor;
        let mut doc = parse(
            "<!doctype html><html><head>\
             <style id=\"a\">p{color:red}</style>\
             <style type=\"text/plain\">p{color:blue}</style>\
             <style id=\"c\" type=\"TEXT/CSS\">p{color:orange}</style>\
             <style media=\"print\">p{color:yellow}</style>\
             <style id=\"b\" media=\"screen\">p{color:green}</style>\
             </head><body><p>x</p></body></html>",
        );
        assert_eq!(doc.author_stylesheets.len(), 4);
        assert_eq!(doc.author_stylesheets().count(), 4);
        assert_eq!(doc.author_stylesheet_media(0), None);
        assert_eq!(doc.author_stylesheet_media(2), Some("print"));
        assert_eq!(doc.author_stylesheet_media(3), Some("screen"));
        let p = find_element(&doc, "p").expect("p exists");
        doc.resolve_styles();
        let color = |doc: &Document| *doc.computed_style(p).expect("style").get_color();
        assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(0, 128, 0, 1.0));

        let style_a = find_by_id(&doc, "style", "a").expect("style a");
        let style_b = find_by_id(&doc, "style", "b").expect("style b");
        let style_c = find_by_id(&doc, "style", "c").expect("style c");
        let text_a = first_child(&doc, style_a);
        assert!(doc.set_text(text_a, "p{color:rgb(0,0,255)}"));
        doc.update_style_element(style_a);
        doc.resolve_styles();
        assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(0, 128, 0, 1.0));

        let text_b = first_child(&doc, style_b);
        assert!(doc.set_text(text_b, "p{color:rgb(255,0,255)}"));
        doc.update_style_element(style_b);
        doc.resolve_styles();
        assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(255, 0, 255, 1.0));

        assert!(doc.remove_stylesheet_for_node(style_b));
        doc.resolve_styles();
        assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(255, 165, 0, 1.0));
        assert!(doc.remove_stylesheet_for_node(style_c));
        doc.resolve_styles();
        assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(0, 0, 255, 1.0));
        assert!(!doc.remove_stylesheet_for_node(style_b));
    }

    #[test]
    fn first_base_href_resolves_against_document_url_and_skips_inert_trees() {
        let html = "<!doctype html><html><head>\
                    <template><base href=\"/tpl/\"></template>\
                    <svg><base href=\"/svg/\"></base></svg>\
                    <base href=\"/first/\"><base href=\"/second/\">\
                    </head><body></body></html>";
        let doc = parse(html);
        assert_eq!(doc.document_url().as_str(), "https://example.test/");
        assert_eq!(doc.base_url().as_str(), "https://example.test/first/");

        let mut updated = parse("<!doctype html><html></html>");
        updated.set_base_url(Url::parse("https://example.test/sub/").expect("url"));
        assert_eq!(updated.document_url().as_str(), "https://example.test/");
        assert_eq!(updated.base_url().as_str(), "https://example.test/sub/");
    }

    #[test]
    fn font_face_rules_are_collected_from_author_stylesheets() {
        let mut doc = parse(
            "<!doctype html><html><head><style>\
             @font-face { font-family: \"X\"; src: url(\"x.woff2\"); }\
             p { color: red; }</style></head></html>",
        );
        assert_eq!(doc.collect_font_face_rules().len(), 1);
    }

    #[test]
    fn deep_nested_div_parse_is_time_bounded() {
        use std::time::Instant;
        let mut html = String::from("<!doctype html><html><body>");
        for _ in 0..20_000 {
            html.push_str("<div>");
        }
        for _ in 0..20_000 {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");
        let started = Instant::now();
        let doc = parse(&html);
        assert!(doc.live_node_count() > 20_000);
        assert!(
            started.elapsed().as_secs() < 10,
            "deep parse took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn foster_parented_divs_parse_is_time_bounded() {
        use std::time::Instant;
        let mut html = String::from("<!doctype html><html><body><table>");
        for _ in 0..20_000 {
            html.push_str("<div>x</div>");
        }
        html.push_str("</table></body></html>");
        let started = Instant::now();
        let doc = parse(&html);
        assert!(doc.live_node_count() > 20_000);
        assert!(
            started.elapsed().as_secs() < 10,
            "foster parse took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn many_style_elements_parse_is_time_bounded() {
        use std::time::Instant;
        let mut html = String::from("<!doctype html><html><head>");
        for _ in 0..2_000 {
            html.push_str("<style>p{color:red}</style>");
        }
        html.push_str("</head><body><p>x</p></body></html>");
        let started = Instant::now();
        let doc = parse(&html);
        assert_eq!(doc.author_stylesheets.len(), 2_000);
        assert!(
            started.elapsed().as_secs() < 10,
            "style parse took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn declarative_shadow_rejects_disallowed_hosts_and_accepts_case_insensitive_mode() {
        let doc = parse(
            "<!doctype html><html><body>\
             <a id=\"link\"><template shadowrootmode=\"open\"><span id=\"inner\">x</span></template></a>\
             <div id=\"host\"><template shadowrootmode=\"ClOsEd\"><em id=\"inside\">y</em></template></div>\
             </body></html>",
        );
        let link = find_by_id(&doc, "a", "link").expect("link");
        assert!(doc.element(link).and_then(|el| el.shadow_root()).is_none());
        assert!(find_element(&doc, "template").is_some());
        let host = find_by_id(&doc, "div", "host").expect("host");
        let shadow = doc
            .element(host)
            .and_then(|el| el.shadow_root())
            .expect("shadow root attached");
        assert_eq!(
            doc.shadow_root_data(shadow).map(|data| data.mode),
            Some(crate::element::ShadowRootMode::Closed)
        );
        let inside = doc
            .links(shadow)
            .and_then(|links| links.first_child())
            .expect("shadow child");
        assert_eq!(doc.attr(inside, &local_name!("id")), Some("inside"));
        assert_eq!(
            doc.links(inside).and_then(|links| links.parent),
            Some(shadow)
        );
    }

    #[test]
    fn writing_the_base_href_moves_the_epoch_when_the_base_url_stays_equal() {
        let mut doc =
            parse("<!doctype html><html><head><base href=\"file:///C:/a/b\"></head></html>");
        let base = find_element(&doc, "base").expect("base");
        let (epoch, url) = (doc.base_epoch(), doc.base_url().clone());
        let href = LocalName::from("href");
        doc.set_attr(base, href, NamespaceId::None, None, "file://h/C:/a/b");
        assert_eq!(
            doc.base_url(),
            &url,
            "the url crate drops a host before a drive letter"
        );
        assert_ne!(doc.base_epoch(), epoch, "baseURI must be resolved again");
    }

    #[test]
    fn base_href_updates_dynamically_and_allows_foreign_object() {
        let mut doc = parse("<!doctype html><html><head></head><body></body></html>");
        let head = find_element(&doc, "head").expect("head");
        let base = doc.create_element(LocalName::from("base"), NamespaceId::Html, None);
        doc.set_attr(
            base,
            LocalName::from("href"),
            NamespaceId::None,
            None,
            "/first/",
        );
        doc.append_child(head, base);
        assert_eq!(doc.base_url().as_str(), "https://example.test/first/");
        assert_eq!(doc.document_url().as_str(), "https://example.test/");
        doc.set_attr(
            base,
            LocalName::from("href"),
            NamespaceId::None,
            None,
            "/second/",
        );
        assert_eq!(doc.base_url().as_str(), "https://example.test/second/");
        let second = doc.create_element(LocalName::from("base"), NamespaceId::Html, None);
        doc.set_attr(
            second,
            LocalName::from("href"),
            NamespaceId::None,
            None,
            "/third/",
        );
        doc.append_child(head, second);
        assert_eq!(doc.base_url().as_str(), "https://example.test/second/");
        doc.remove_node(base);
        assert_eq!(doc.base_url().as_str(), "https://example.test/third/");
        assert!(doc.remove_attr(second, &LocalName::from("href"), NamespaceId::None));
        assert_eq!(doc.base_url().as_str(), "https://example.test/");

        let foreign = parse(
            "<!doctype html><html><body>\
             <svg><foreignObject><base href=\"/fo/\"></foreignObject></svg>\
             </body></html>",
        );
        assert_eq!(foreign.base_url().as_str(), "https://example.test/fo/");
    }

    #[test]
    fn duplicate_custom_namespace_attributes_keep_distinct_uris() {
        let doc = parse_xml(
            "<root xmlns:a=\"urn:a\" xmlns:b=\"urn:b\" a:id=\"1\" b:id=\"2\"/>",
            base_url(),
            Viewport::default(),
        );
        let root = find_element(&doc, "root").expect("root");
        let el = doc.element(root).expect("root element");
        let attrs = el.attrs(doc.attr_pool());
        let ids: Vec<(&str, &str, &str)> = attrs
            .iter()
            .enumerate()
            .filter(|(_, attr)| &*attr.local == "id")
            .map(|(index, attr)| {
                let slot = el.attr_start + index as u32;
                (
                    doc.attr_pool()
                        .prefix(slot)
                        .map(|p| p.as_ref())
                        .unwrap_or(""),
                    doc.attr_pool()
                        .custom_attr_ns(slot)
                        .map(|ns| ns.as_str())
                        .unwrap_or(""),
                    doc.strings().get(attr.value),
                )
            })
            .collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.contains(&("a", "urn:a", "1")), "{ids:?}");
        assert!(ids.contains(&("b", "urn:b", "2")), "{ids:?}");
        let html = doc.outer_html(root);
        assert!(html.contains("xmlns:a=\"urn:a\""), "{html}");
        assert!(html.contains("xmlns:b=\"urn:b\""), "{html}");
        assert!(html.contains("a:id=\"1\""), "{html}");
        assert!(html.contains("b:id=\"2\""), "{html}");
    }

    #[test]
    fn many_options_parse_is_time_bounded_and_selects_one_option() {
        use std::time::Instant;
        let mut html = String::from("<!doctype html><html><body><select required>");
        for i in 0..20_000 {
            html.push_str(&format!("<option>o{i}</option>"));
        }
        html.push_str("</select></body></html>");
        let started = Instant::now();
        let doc = parse(&html);
        assert!(
            started.elapsed().as_secs() < 10,
            "option parse took {:?}",
            started.elapsed()
        );
        let select = find_element(&doc, "select").expect("select");
        assert_eq!(
            crate::stylo_bridge::matches_selector(&doc, select, ":valid"),
            Ok(true)
        );
        let mut checked = 0;
        let mut stack = vec![select];
        while let Some(id) = stack.pop() {
            if doc
                .element(id)
                .is_some_and(|el| el.local_name == local_name!("option"))
                && doc
                    .element(id)
                    .is_some_and(|el| el.state().contains(stylo_dom::ElementState::CHECKED))
            {
                checked += 1;
            }
            let mut child = doc.last_child(id);
            while let Some(child_id) = child {
                stack.push(child_id);
                child = doc.prev_sibling(child_id);
            }
        }
        assert_eq!(checked, 1);
    }

    #[test]
    fn deep_contenteditable_parse_is_time_bounded() {
        use std::time::Instant;
        let mut html = String::from("<!doctype html><html><body>");
        for _ in 0..4_000 {
            html.push_str("<div contenteditable=\"true\">");
        }
        html.push('x');
        for _ in 0..4_000 {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");
        let started = Instant::now();
        let doc = parse(&html);
        assert!(
            started.elapsed().as_secs() < 10,
            "contenteditable parse took {:?}",
            started.elapsed()
        );
        let body = find_element(&doc, "body").expect("body");
        let deepest = find_element(&doc, "div").expect("div");
        assert!(doc
            .element(deepest)
            .expect("div")
            .state()
            .contains(stylo_dom::ElementState::READWRITE));
        assert!(doc.links(body).is_some());
    }

    #[test]
    fn many_base_elements_parse_is_time_bounded_and_track_first() {
        use std::time::Instant;
        let mut html = String::from("<!doctype html><html><head>");
        for i in 0..10_000 {
            html.push_str(&format!("<base href=\"/b{i}/\">"));
        }
        html.push_str("</head><body></body></html>");
        let started = Instant::now();
        let mut doc = parse(&html);
        assert!(
            started.elapsed().as_secs() < 10,
            "base parse took {:?}",
            started.elapsed()
        );
        assert_eq!(doc.base_url().as_str(), "https://example.test/b0/");
        let head = find_element(&doc, "head").expect("head");
        let first = doc
            .links(head)
            .and_then(|links| links.first_child())
            .expect("first base");
        doc.remove_node(first);
        assert_eq!(doc.base_url().as_str(), "https://example.test/b1/");
        let inserted = doc.create_element(LocalName::from("base"), NamespaceId::Html, None);
        doc.set_attr(
            inserted,
            LocalName::from("href"),
            NamespaceId::None,
            None,
            "/before/",
        );
        let current_first = doc
            .links(head)
            .and_then(|links| links.first_child())
            .expect("current first base");
        assert!(doc.insert_before(current_first, inserted));
        assert_eq!(doc.base_url().as_str(), "https://example.test/before/");
    }

    #[test]
    fn template_style_is_not_counted_as_connected_style() {
        let doc = parse(
            "<!doctype html><html><head><template><style>p{color:red}</style></template></head><body><p>x</p></body></html>",
        );
        assert!(!doc.has_style_elements());
        let styled = parse(
            "<!doctype html><html><head><style>p{color:red}</style></head><body><p>x</p></body></html>",
        );
        assert!(styled.has_style_elements());
    }

    #[test]
    fn adjacent_text_chunks_coalesce_into_one_text_node() {
        let doc = {
            let sink = WaveTreeSink::new(Box::new(Document::new()));
            let document = sink.get_document();
            let name = QualName::new(None, ns!(html), LocalName::from("div"));
            let div = sink.create_element(name, Vec::new(), ElementFlags::default());
            TreeSink::append(&sink, &document, NodeOrText::AppendNode(div.clone()));
            let first = NodeOrText::AppendText(StrTendril::from_slice("hello"));
            TreeSink::append(&sink, &div, first);
            let second = NodeOrText::AppendText(StrTendril::from_slice(" world"));
            TreeSink::append(&sink, &div, second);
            *TreeSink::finish(sink)
        };
        let div = find_element(&doc, "div").expect("div exists");
        let first = first_child(&doc, div);
        assert_eq!(doc.text(first), Some("hello world"));
    }

    #[test]
    fn many_hrefless_base_elements_parse_is_time_bounded() {
        use std::time::Instant;
        let mut html = String::from("<!doctype html><html><head>");
        for _ in 0..10_000 {
            html.push_str("<base>");
        }
        html.push_str("</head><body>");
        for _ in 0..10_000 {
            html.push_str("<div>x</div>");
        }
        html.push_str("</body></html>");
        let started = Instant::now();
        let doc = parse(&html);
        let elapsed = started.elapsed();
        assert!(doc.live_node_count() > 20_000);
        assert_eq!(doc.base_url().as_str(), "https://example.test/");
        assert!(elapsed.as_secs_f64() < 1.0, "base parse took {elapsed:?}");
    }

    #[test]
    fn fragment_parsing_disables_declarative_shadow_roots() {
        let mut doc = Document::new();
        let frag = doc.parse_fragment(
            "<div id=\"host\"><template shadowrootmode=\"open\">\
             <span id=\"inner\">x</span></template></div>",
            LocalName::from("div"),
            NamespaceId::Html,
            true,
        );
        let mut host = None;
        let mut stack = vec![frag];
        while let Some(id) = stack.pop() {
            if doc.attr(id, &local_name!("id")) == Some("host") {
                host = Some(id);
            }
            let mut child = doc.last_child(id);
            while let Some(child_id) = child {
                stack.push(child_id);
                child = doc.prev_sibling(child_id);
            }
        }
        let host = host.expect("host exists");
        assert!(doc.element(host).and_then(|el| el.shadow_root()).is_none());
        let html = doc.outer_html(frag);
        assert!(
            html.contains("<template shadowrootmode=\"open\">"),
            "{html}"
        );
        assert!(html.contains("<span id=\"inner\">x</span>"), "{html}");
    }

    #[test]
    fn selectedcontent_clones_selected_option_children() {
        let doc = parse(
            "<!doctype html><html><body>\
             <select id=\"s\"><button><selectedcontent id=\"sc\"></selectedcontent></button>\
             <option id=\"a\">Alpha</option>\
             <option id=\"b\" selected><span>Beta</span></option></select>\
             <select id=\"s2\"><button><selectedcontent id=\"sc2\"></selectedcontent></button>\
             <option>First</option><option>Second</option></select>\
             </body></html>",
        );
        let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
        assert_eq!(doc.inner_html(sc), "<span>Beta</span>");
        let sc2 = find_by_id(&doc, "selectedcontent", "sc2").expect("sc2");
        assert_eq!(doc.inner_html(sc2), "First");

        let mut runtime = parse(
            "<!doctype html><html><body><select id=\"s3\">\
             <selectedcontent id=\"sc3\"></selectedcontent>\
             <option id=\"a3\">One</option><option id=\"b3\">Two</option>\
             </select></body></html>",
        );
        let sc3 = find_by_id(&runtime, "selectedcontent", "sc3").expect("sc3");
        let b3 = find_by_id(&runtime, "option", "b3").expect("b3");
        assert_eq!(runtime.inner_html(sc3), "One");
        assert!(runtime.set_attr(b3, LocalName::from("selected"), NamespaceId::None, None, ""));
        assert_eq!(runtime.inner_html(sc3), "Two");
    }

    #[test]
    fn selectedcontent_deep_nesting_no_overflow() {
        const DEPTH: usize = 3_000;
        let mut html = String::from(
            "<!doctype html><html><body><select><button><selectedcontent id=\"sc\"></selectedcontent></button><option id=\"o\">",
        );
        for _ in 0..DEPTH {
            html.push_str("<div>");
        }
        html.push('x');
        for _ in 0..DEPTH {
            html.push_str("</div>");
        }
        html.push_str("</option></select></body></html>");
        let doc = parse(&html);
        let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
        let mut depth = 0;
        let mut current = doc.links(sc).and_then(|l| l.first_child());
        while let Some(id) = current {
            if doc
                .element(id)
                .is_some_and(|el| el.local_name == local_name!("div"))
            {
                depth += 1;
            }
            current = doc.links(id).and_then(|l| l.first_child());
        }
        assert_eq!(depth, DEPTH);
    }

    #[test]
    fn selectedcontent_10000_options_parse_linear() {
        use std::time::{Duration, Instant};
        fn build(count: usize) -> String {
            let mut html = String::from(
                "<!doctype html><html><body><select><button><selectedcontent id=\"sc\"></selectedcontent></button>",
            );
            for i in 0..count {
                html.push_str(&format!("<option>o{i}</option>"));
            }
            html.push_str("</select></body></html>");
            html
        }
        let html5 = build(5_000);
        let html10 = build(10_000);
        let started = Instant::now();
        let doc5 = parse(&html5);
        let t5 = started.elapsed();
        let started = Instant::now();
        let doc10 = parse(&html10);
        let t10 = started.elapsed();
        assert!(doc5.live_node_count() > 5_000);
        assert!(doc10.live_node_count() > 10_000);
        let sc = find_by_id(&doc10, "selectedcontent", "sc").expect("sc");
        assert_eq!(doc10.inner_html(sc), "o0");
        assert!(
            t10.as_secs_f64() < 2.0,
            "10k selectedcontent parse took {t10:?} (5k {t5:?})"
        );
        assert!(
            t10 < t5 * 5 + Duration::from_millis(100),
            "selectedcontent parse not linear: 5k {t5:?}, 10k {t10:?}"
        );
    }

    #[test]
    fn selectedcontent_template_shadow_and_omits_scripts_iframes() {
        let mut doc = parse(
            "<!doctype html><html><body><select id=\"s\">\
             <button><selectedcontent id=\"sc\"></selectedcontent></button>\
             <option id=\"o\" selected>\
             <script>alert(1)</script><iframe>f</iframe><embed><object></object>\
             <template id=\"tpl\"><span id=\"tpl_inner\">tpl</span></template>\
             <div id=\"host\"><template shadowrootmode=\"open\" shadowrootclonable>\
             <b id=\"shadow_inner\">shadow</b></template></div>\
             <span id=\"closed\"><template shadowrootmode=\"open\">\
             <i id=\"closed_inner\">no</i></template></span>\
             </option></select></body></html>",
        );
        let select = find_by_id(&doc, "select", "s").expect("select");
        let option = find_by_id(&doc, "option", "o").expect("option");
        let frame = doc.create_element(LocalName::from("frame"), NamespaceId::Html, None);
        doc.append_child(option, frame);
        super::sync_selectedcontent(&mut doc, select, Some(option));
        let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
        let mut tags = Vec::new();
        let mut stack = vec![sc];
        while let Some(id) = stack.pop() {
            let mut child = doc.last_child(id);
            while let Some(child_id) = child {
                child = doc.prev_sibling(child_id);
                if let Some(el) = doc.element(child_id) {
                    tags.push(el.local_name.to_string());
                    stack.push(child_id);
                }
            }
        }
        for skipped in ["script", "iframe", "embed", "object", "frame"] {
            assert!(!tags.iter().any(|tag| tag == skipped), "{tags:?}");
        }
        let tpl = doc
            .query_selector(sc, "template")
            .expect("query parses")
            .expect("template cloned");
        let contents = doc
            .element(tpl)
            .and_then(|el| el.template_contents())
            .expect("template contents cloned");
        let tpl_inner = doc
            .query_selector(contents, "#tpl_inner")
            .expect("query parses")
            .expect("template child cloned");
        assert_eq!(doc.inner_html(tpl_inner), "tpl");
        let host = doc
            .query_selector(sc, "#host")
            .expect("query parses")
            .expect("host cloned");
        let shadow = doc
            .element(host)
            .and_then(|el| el.shadow_root())
            .expect("clonable shadow cloned");
        assert!(doc
            .shadow_root_data(shadow)
            .is_some_and(|data| data.options.clonable));
        let shadow_inner = doc
            .query_selector(shadow, "#shadow_inner")
            .expect("query parses")
            .expect("shadow child cloned");
        assert_eq!(doc.inner_html(shadow_inner), "shadow");
        let closed = doc
            .query_selector(sc, "#closed")
            .expect("query parses")
            .expect("closed host cloned");
        assert!(doc
            .element(closed)
            .and_then(|el| el.shadow_root())
            .is_none());
    }

    #[test]
    fn selectedcontent_cloned_option_not_an_option() {
        let mut doc = parse(
            "<!doctype html><html><body><select id=\"s\" required>\
             <button><selectedcontent id=\"sc\"></selectedcontent></button>\
             </select></body></html>",
        );
        let select = find_by_id(&doc, "select", "s").expect("select");
        let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
        let outer = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
        doc.set_attr(
            outer,
            LocalName::from("id"),
            NamespaceId::None,
            None,
            "outer",
        );
        let inner = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
        doc.set_attr(
            inner,
            LocalName::from("id"),
            NamespaceId::None,
            None,
            "inner",
        );
        doc.append_child(outer, inner);
        doc.append_child(select, outer);
        let options = doc.collect_select_options(select);
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].0, outer);
        let selected = doc
            .element(select)
            .and_then(|el| el.rare())
            .and_then(|rare| rare.selected_option);
        assert_eq!(selected, Some(outer));
        let cloned_inner = doc
            .query_selector(sc, "option")
            .expect("query parses")
            .expect("cloned option");
        assert_ne!(cloned_inner, outer);
        assert_ne!(Some(cloned_inner), selected);
        assert_eq!(doc.collect_select_options(select).len(), 1);
        doc.remove_node(outer);
        let selected = doc
            .element(select)
            .and_then(|el| el.rare())
            .and_then(|rare| rare.selected_option);
        assert_eq!(selected, None);
        assert_eq!(doc.collect_select_options(select).len(), 0);
    }

    #[test]
    fn selectedcontent_between_options_keeps_first_selected() {
        let doc = parse(
            "<!doctype html><html><body><select>\
             <option id=\"a\">First</option>\
             <selectedcontent id=\"sc\"></selectedcontent>\
             <option id=\"b\">Second</option>\
             </select></body></html>",
        );
        let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
        assert_eq!(doc.inner_html(sc), "First");
    }

    #[test]
    fn selectedcontent_multiple_targets_and_multiple_attr() {
        let mut doc = parse(
            "<!doctype html><html><body><select id=\"s\" required>\
             <selectedcontent id=\"sc1\"></selectedcontent>\
             <button><selectedcontent id=\"sc2\"></selectedcontent></button>\
             <option id=\"a\" selected>Alpha</option>\
             </select></body></html>",
        );
        let select = find_by_id(&doc, "select", "s").expect("select");
        let sc1 = find_by_id(&doc, "selectedcontent", "sc1").expect("sc1");
        let sc2 = find_by_id(&doc, "selectedcontent", "sc2").expect("sc2");
        assert_eq!(doc.inner_html(sc1), "Alpha");
        assert_eq!(doc.inner_html(sc2), "Alpha");
        assert!(doc.set_attr(
            select,
            LocalName::from("multiple"),
            NamespaceId::None,
            None,
            ""
        ));
        assert_eq!(doc.inner_html(sc1), "");
        assert_eq!(doc.inner_html(sc2), "");
        assert!(doc.remove_attr(select, &LocalName::from("multiple"), NamespaceId::None));
        assert_eq!(doc.inner_html(sc1), "Alpha");
        assert_eq!(doc.inner_html(sc2), "Alpha");
        let sc3 = doc.create_element(LocalName::from("selectedcontent"), NamespaceId::Html, None);
        let parent = doc
            .links(sc2)
            .and_then(|links| links.parent)
            .expect("button parent");
        doc.append_child(parent, sc3);
        assert_eq!(doc.inner_html(sc3), "Alpha");
    }

    #[test]
    fn deep_nested_parse_with_base_is_linear() {
        use std::time::{Duration, Instant};
        fn build(depth: usize) -> String {
            let mut html =
                String::from("<!doctype html><html><head><base href=\"/b/\"></head><body>");
            for _ in 0..depth {
                html.push_str("<div>");
            }
            for _ in 0..depth {
                html.push_str("</div>");
            }
            html.push_str("</body></html>");
            html
        }
        let html5 = build(5_000);
        let html10 = build(10_000);
        let started = Instant::now();
        let doc5 = parse(&html5);
        let t5 = started.elapsed();
        let started = Instant::now();
        let doc10 = parse(&html10);
        let t10 = started.elapsed();
        assert!(doc5.live_node_count() > 5_000);
        assert!(doc10.live_node_count() > 10_000);
        assert_eq!(doc10.base_url().as_str(), "https://example.test/b/");
        assert!(
            t10.as_secs_f64() < 2.0,
            "deep base parse took {t10:?} (5k {t5:?})"
        );
        assert!(
            t10 < t5 * 5 + Duration::from_millis(100),
            "deep base parse not linear: 5k {t5:?}, 10k {t10:?}"
        );
    }

    #[test]
    fn xhtml_prefix_sniff_decides_once_the_root_tag_is_read() {
        use super::{is_xhtml_document, is_xhtml_document_prefix};
        assert_eq!(
            is_xhtml_document_prefix("<!DOCTYPE html><html lang=\"en\"><head>"),
            Some(false)
        );
        assert_eq!(
            is_xhtml_document_prefix("<!doctype html>\n<html>"),
            Some(false)
        );
        assert_eq!(is_xhtml_document_prefix("<?xml"), None);
        for html in [
            "",
            "\u{feff}",
            "<?xml version=\"1.0\"?><html></html>",
            "<!DOCTYPE html><html lang=\"en\"><body>",
            "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\"><html></html>",
            "<html xmlns=\"http://www.w3.org/1999/xhtml\"></html>",
        ] {
            let whole = is_xhtml_document(html);
            for end in (0..=html.len()).filter(|&end| html.is_char_boundary(end)) {
                if let Some(early) = is_xhtml_document_prefix(&html[..end]) {
                    assert_eq!(early, whole, "{html:?} decided at byte {end}");
                }
            }
        }
    }

    #[test]
    fn noscript_scripting_toggles_parse_tree_ua_rule_and_serialization() {
        use style::values::computed::Display;
        let html = "<!doctype html><html><body>\
                    <noscript><p id='f'>fallback</p></noscript></body></html>";
        let mut on = parse_with_options(
            html,
            base_url(),
            Viewport::default(),
            ParseOptions {
                mode: ParseMode::Html,
                scripting_enabled: true,
            },
        );
        let mut off = parse_with_options(
            html,
            base_url(),
            Viewport::default(),
            ParseOptions {
                mode: ParseMode::Html,
                scripting_enabled: false,
            },
        );
        assert!(on.scripting());
        assert!(!off.scripting());
        let on_noscript = find_element(&on, "noscript").expect("noscript");
        let off_noscript = find_element(&off, "noscript").expect("noscript");
        assert!(on.is_text_node(on.child_at(on_noscript, 0).expect("text")));
        assert!(off.is_element(off.child_at(off_noscript, 0).expect("p")));
        on.resolve_styles();
        off.resolve_styles();
        let display =
            |doc: &Document, node| doc.computed_style(node).expect("style").get_box().display;
        assert_eq!(display(&on, on_noscript), Display::None);
        assert_ne!(display(&off, off_noscript), Display::None);

        let mut manual = Document::new();
        let noscript = manual.create_element(LocalName::from("noscript"), NamespaceId::Html, None);
        let text = manual.create_text("a < b");
        manual.append_child(manual.root(), noscript);
        manual.append_child(noscript, text);
        assert_eq!(manual.inner_html(noscript), "a < b");
        manual.set_scripting(false);
        assert_eq!(manual.inner_html(noscript), "a &lt; b");
    }

    #[test]
    fn parse_html_parts_deferred_streams_slices() {
        use super::parse_html_parts_deferred;
        let doc = parse_html_parts_deferred(
            &["<!doctype html><html><body><p>hel", "lo</p></body></html>"],
            base_url(),
            Viewport::default(),
            true,
        );
        let p = find_element(&doc, "p").expect("p");
        assert_eq!(doc.text_content(p), "hello");
        let xhtml = parse_html_parts_deferred(
            &[
                "<?xml version=\"1.0\"?><html xmlns=\"",
                NS,
                "\"><body/></html>",
            ],
            base_url(),
            Viewport::default(),
            true,
        );
        assert!(xhtml.is_xml());
        assert!(find_element(&xhtml, "body").is_some());
    }
}
