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
use crate::{CloneOptions, Document, InlineStyleCache, NodeId, NodeKind, Viewport};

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
        buf: &str,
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
        buf: &str,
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

    /// The tree sink of a document parser, or `None` for an external token handler.
    fn tree_sink(&self) -> Option<&WaveTreeSink> {
        match self {
            SharedSink::Tree(tb) => Some(&tb.sink),
            SharedSink::External(_) => None,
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
        buf: &str,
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
                    let Some(bytes) = buf.as_bytes().get(ns as usize..ne as usize) else {
                        return false;
                    };
                    let Some(local) = intern_fast_name(bytes, has_upper) else {
                        return false;
                    };
                    attrs.push((local, vs, ve));
                }
                TokenSink::try_process_fast_start_tag(
                    tb.as_ref(),
                    &name,
                    buf,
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

    /// Lend the document this parser is building. Only valid between feeds.
    fn with_document<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        self.tokenizer
            .sink
            .tree_sink()
            .expect("document parser has a tree sink")
            .with_document(f)
    }

    /// Run until the input is exhausted or a `</script>` end tag pauses the parse.
    fn loop_until_script(&self) -> Option<WaveHandle> {
        loop {
            match self.tokenizer.feed(&self.input_buffer) {
                TokenizerResult::Done => return None,
                TokenizerResult::Script(node) => return Some(node),
                TokenizerResult::EncodingIndicator(_) => {}
            }
        }
    }

    /// Feed a chunk and stop at the first `</script>` end tag it completes.
    fn process_paused(&mut self, t: StrTendril) -> Option<WaveHandle> {
        self.input_buffer.push_back(t);
        self.loop_until_script()
    }

    /// Continue from a pause, stopping at the next `</script>` end tag.
    fn resume_paused(&self) -> Option<WaveHandle> {
        self.loop_until_script()
    }

    /// Queue document.write text at the pause point for the next feed to tokenize.
    fn write_text(&self, text: &str) {
        self.input_buffer.push_front(StrTendril::from_slice(text));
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
fn parse_document_base(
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
fn finish_parsed(parsed: Box<Document>) -> Document {
    let mut doc = *parsed;
    doc.settle_style_elements();
    doc.sync_url_target();
    doc
}

/// The HTML parser options every parse uses: keep the BOM, and the scripting flag.
fn html_parse_opts(scripting_enabled: bool) -> ParseOpts {
    let mut opts = ParseOpts::default();
    opts.tokenizer.discard_bom = false;
    opts.tree_builder.scripting_enabled = scripting_enabled;
    opts
}

/// The XML parser options every parse uses: keep the BOM.
fn xml_parse_opts() -> XmlParseOpts {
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

/// A document parse fed in UTF-8 pieces, so the whole source never has to be in memory at once.
/// A piece may end inside a character: its bytes wait for the next piece, so the parser sees the
/// same text as for the whole source, lossy decoding included.
pub struct ParseStream {
    /// The bytes of a character cut at the end of the previous piece.
    carry: Vec<u8>,
    /// Reused buffer for a piece that needs the carried bytes in front of it.
    scratch: Vec<u8>,
    stripped_bom: bool,
    /// Whether feeds stop at `</script>` end tags instead of running to the end.
    pause_at_scripts: bool,
    /// The script node the parse is paused at, if any.
    paused_script: Option<NodeId>,
    parser: StreamParser,
    /// Parsed inline `<style>` sheets, shared with documents that re-parse the same HTML.
    style_cache: Rc<RefCell<InlineStyleCache>>,
}

/// The parser the caller chose. The parsers are boxed: the XML one is much smaller than the
/// HTML one.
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

    fn finish(self) -> Box<Document> {
        match self {
            StreamParser::Html(parser) => parser.finish(),
            StreamParser::Xml(parser) => parser.finish(),
        }
    }

    /// Lend the live document between feeds for either parser.
    fn with_document<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        match self {
            StreamParser::Html(parser) => parser.with_document(f),
            StreamParser::Xml(parser) => parser.tokenizer.sink.sink.with_document(f),
        }
    }

    /// Feed a chunk and stop at the first `</script>` end tag it completes.
    fn process_paused(&mut self, text: StrTendril) -> Option<NodeId> {
        match self {
            StreamParser::Html(parser) => parser.process_paused(text).map(|handle| handle.id),
            StreamParser::Xml(parser) => {
                parser.process(text);
                None
            }
        }
    }

    /// Continue from a pause, stopping at the next `</script>` end tag.
    fn resume_paused(&mut self) -> Option<NodeId> {
        match self {
            StreamParser::Html(parser) => parser.resume_paused().map(|handle| handle.id),
            StreamParser::Xml(_) => None,
        }
    }

    /// Queue document.write text at the pause point. XML has no script pause.
    fn write_text(&mut self, text: &str) -> bool {
        match self {
            StreamParser::Html(parser) => {
                parser.write_text(text);
                true
            }
            StreamParser::Xml(_) => false,
        }
    }
}

impl ParseStream {
    /// Open a parse of a document served from `base_url` in the given viewport. `xml` picks the
    /// parser, as the content type does.
    pub fn new(base_url: Url, viewport: Viewport, scripting_enabled: bool, xml: bool) -> Self {
        let style_cache = Rc::new(RefCell::new(InlineStyleCache::default()));
        let mut doc = parse_document_base(base_url, viewport, scripting_enabled, xml, 0);
        doc.set_inline_style_cache(Rc::clone(&style_cache));
        Self {
            carry: Vec::new(),
            scratch: Vec::new(),
            stripped_bom: false,
            pause_at_scripts: false,
            paused_script: None,
            parser: open_parser(xml, doc, scripting_enabled),
            style_cache,
        }
    }

    /// The inline `<style>` cache that this stream shares with the documents it opens.
    pub fn style_cache(&self) -> Rc<RefCell<InlineStyleCache>> {
        Rc::clone(&self.style_cache)
    }

    /// Lend the live document between two feeds. Text carried from a split character and the
    /// work finish does (styles, template shadows, dirty controls) are not applied yet.
    pub fn with_document<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        self.parser.with_document(f)
    }

    /// Feed bytes and pause at the first `</script>` end tag the chunk completes, returning its
    /// node. Input after the script stays queued for [`ParseStream::resume`].
    pub fn feed_paused(&mut self, bytes: &[u8]) -> Option<NodeId> {
        self.pause_at_scripts = true;
        if bytes.is_empty() {
            return self.paused_script;
        }
        let script = self.feed_bytes(bytes);
        self.paused_script = script;
        script
    }

    /// Continue a paused parse, pausing at the next `</script>` end tag. `None` means the
    /// buffered input is exhausted.
    pub fn resume(&mut self) -> Option<NodeId> {
        let script = self.parser.resume_paused();
        self.paused_script = script;
        script
    }

    /// Insert document.write text at the pause point. False when not paused at a script.
    pub fn write_document(&mut self, text: &str) -> bool {
        if self.paused_script.is_none() {
            return false;
        }
        self.parser.write_text(text)
    }

    /// Feed the next bytes of the source, which may end inside a character.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.pause_at_scripts = false;
        self.paused_script = None;
        let _ = self.feed_bytes(bytes);
    }

    /// Feed bytes, returning the script node the tokenizer paused at, if any.
    fn feed_bytes(&mut self, bytes: &[u8]) -> Option<NodeId> {
        if bytes.is_empty() {
            return None;
        }
        if self.carry.is_empty() {
            if let Ok(text) = std::str::from_utf8(bytes) {
                return self.push_text(text);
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
        let script = match std::str::from_utf8(complete) {
            Ok(text) => self.push_text(text),
            Err(_) => {
                let text = String::from_utf8_lossy(complete);
                self.push_text(&text)
            }
        };
        self.scratch = buffer;
        script
    }

    /// Finish the parse and return the document.
    pub fn finish(mut self) -> Document {
        self.pause_at_scripts = false;
        self.paused_script = None;
        if !self.carry.is_empty() {
            let tail = String::from_utf8_lossy(&self.carry).into_owned();
            self.carry.clear();
            let _ = self.push_text(&tail);
        }
        let mut doc = finish_parsed(self.parser.finish());
        // Only a prefix parse shares these sheets. Kept, they would pin the first ones that
        // scripts add for as long as the document lives.
        doc.rare_doc_mut().inline_style_cache = None;
        doc
    }

    /// Drop a leading U+FEFF from the first text, as `feed_parts` does for a whole source.
    fn push_text(&mut self, text: &str) -> Option<NodeId> {
        if text.is_empty() {
            return None;
        }
        let text = if self.stripped_bom {
            text
        } else {
            self.stripped_bom = true;
            text.strip_prefix('\u{feff}').unwrap_or(text)
        };
        if text.is_empty() {
            return None;
        }
        if self.pause_at_scripts {
            return self.parser.process_paused(StrTendril::from_slice(text));
        }
        self.parser.process(StrTendril::from_slice(text));
        None
    }
}

/// Open the parser for `doc`, which is HTML or XML as the caller chose.
fn open_parser(is_xml: bool, doc: Document, scripting: bool) -> StreamParser {
    let sink = WaveTreeSink::new(Box::new(doc));
    if is_xml {
        StreamParser::Xml(Box::new(xml5ever::driver::parse_document(
            sink,
            xml_parse_opts(),
        )))
    } else {
        StreamParser::Html(Box::new(parse_html_document(
            sink,
            html_parse_opts(scripting),
        )))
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

    /// Lend the live document between parser calls. No tree-builder borrow may be held.
    fn with_document<R>(&self, f: impl FnOnce(&mut Document) -> R) -> R {
        let mut slot = self.doc.borrow_mut();
        let doc = slot.as_mut().expect("parse document is live");
        f(&mut **doc)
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
    if node == parent {
        doc.remove_node(node);
        return;
    }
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
        .is_some_and(|el| el.ns().is_html() && *doc.tag_name(el) == local_name!("style"));
    if !is_style {
        return;
    }
    doc.update_style_element(node);
    doc.settle_streamed_style(node);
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
                .is_some_and(|el| el.ns().is_html() && *doc.tag_name(el) == local_name!("template"))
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
                if node.id == parent.id {
                    return;
                }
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
        let tag = doc.html_tag(node.id);
        let is_option = tag == Some(&local_name!("option"));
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
    fn parent_or_self(&self, handle: &Self::Handle) -> Self::Handle {
        let parent = self
            .doc_ref()
            .links(handle.id)
            .and_then(|links| links.parent);
        parent.map_or_else(|| handle.clone(), WaveHandle::non_element)
    }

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
            if id != parent.id {
                doc.append_fresh_child(parent.id, id);
            }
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
    }
}

/// The enabled `<selectedcontent>` elements of `select` in tree order. HTML disables those inside
/// an `<option>`, a nested `<select>` or another `<selectedcontent>`, so a copy never feeds itself.
fn collect_selectedcontents(doc: &Document, select: NodeId) -> Vec<NodeId> {
    let mut targets = Vec::new();
    let mut stack = Vec::new();
    doc.push_children_reversed(select, &mut stack);
    while let Some(id) = stack.pop() {
        let Some(el) = doc.element(id) else {
            continue;
        };
        let is_html = el.ns().is_html();
        if is_html && *doc.tag_name(el) == local_name!("selectedcontent") {
            targets.push(id);
            continue;
        }
        if is_html
            && (*doc.tag_name(el) == local_name!("select")
                || *doc.tag_name(el) == local_name!("option"))
        {
            continue;
        }
        doc.push_children_reversed(id, &mut stack);
    }
    targets
}

pub(crate) fn subtree_contains_selectedcontent(doc: &Document, root: NodeId) -> bool {
    let Some(root_el) = doc.element(root) else {
        return false;
    };
    if root_el.ns().is_html() {
        if *doc.tag_name(root_el) == local_name!("selectedcontent") {
            return true;
        }
        if *doc.tag_name(root_el) == local_name!("select") {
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
            if el.ns().is_html() {
                if *doc.tag_name(el) == local_name!("selectedcontent") {
                    return true;
                }
                if *doc.tag_name(el) == local_name!("select") {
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
    let mut children = Vec::new();
    let mut child = option
        .and_then(|option| doc.links(option))
        .and_then(|links| links.first_child());
    while let Some(id) = child {
        children.push(id);
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    for &content in &targets {
        while let Some(old) = doc.links(content).and_then(|links| links.first_child()) {
            doc.remove_node(old);
        }
    }
    for content in targets {
        for &child in &children {
            if let Some(cloned) = doc.clone_subtree(child, CloneOptions::SELECTED_CONTENT) {
                doc.append_fresh_child(content, cloned);
            }
        }
        doc.mark_node_dirty(content, true, true);
        doc.mark_style_change_at(content);
        doc.sync_url_target_after_move(content);
    }
}

#[cfg(test)]
mod stream_tests;

#[cfg(test)]
mod tests;
