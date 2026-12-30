// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Chunked document parse streaming and the shared parser driver.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use html5ever::tendril::{StrTendril, TendrilSink};
use url::Url;
use html5ever::tokenizer::{BufferQueue, TokenizerOpts};
use html5ever::tree_builder::TreeBuilder;
use html5ever::{local_name, ParseOpts, TokenizerResult};

use crate::element::NamespaceId;
use crate::{Document, InlineStyleCache, NodeId, Viewport};

/// A script end tag the parser stopped at, with its kind by the HTML standard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScriptPause(pub NodeId, pub ScriptKind);

/// How a script element is classified when the parser stops at its end tag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScriptKind {
    BlockingClassic,
    Async,
    Defer,
    Module,
    ImportMap,
    NotRunType,
    NotRunLanguage,
    NotRunForEvent,
    NotRunEmptySrc,
    NotRunNoModule,
    NotRunNoSource,
}

use super::entry::{finish_parsed, html_parse_opts, parse_document_base, xml_parse_opts};
use super::sink::{ParseEvent, WaveHandle, WaveTreeSink};
use super::tokenizer::{SharedSink, SharedTokenizer, shared_tokenizer};

pub(super) struct HtmlParser {
    tokenizer: SharedTokenizer,
    input_buffer: BufferQueue,
    pending_writes: String,
}

impl HtmlParser {
    fn loop_until_done(&mut self) {
        self.flush_writes();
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

    /// Run until the input is exhausted or any script end tag pauses the parse.
    fn loop_until_script(&mut self) -> Option<ScriptPause> {
        self.flush_writes();
        loop {
            match self.tokenizer.feed(&self.input_buffer) {
                TokenizerResult::Done => return None,
                TokenizerResult::Script(node) => {
                    if let Some(kind) = self.with_document(|doc| classify_script(doc, node.id)) {
                        return Some(ScriptPause(node.id, kind));
                    }
                }
                TokenizerResult::EncodingIndicator(_) => {}
            }
        }
    }

    /// Feed a chunk and stop at the first script end tag it completes.
    fn process_paused(&mut self, t: StrTendril) -> Option<ScriptPause> {
        self.input_buffer.push_back(t);
        self.loop_until_script()
    }

    /// Continue from a pause, stopping at the next script end tag.
    fn resume_paused(&mut self) -> Option<ScriptPause> {
        self.loop_until_script()
    }

    /// Queue document.write text at the pause point for the next feed to tokenize.
    fn write_text(&mut self, text: &str) {
        self.pending_writes.push_str(text);
    }

    fn flush_writes(&mut self) {
        let writes = std::mem::take(&mut self.pending_writes);
        if !writes.is_empty() {
            self.input_buffer
                .push_front(StrTendril::from_slice(&writes));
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

    fn finish(mut self) -> Self::Output {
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

pub(super) fn parse_html_document(sink: WaveTreeSink, opts: ParseOpts) -> HtmlParser {
    let tb: TreeBuilder<WaveHandle, WaveTreeSink> = TreeBuilder::new(sink, opts.tree_builder);
    let tokenizer = shared_tokenizer(SharedSink::Tree(Box::new(tb)), opts.tokenizer);
    HtmlParser {
        tokenizer,
        input_buffer: BufferQueue::default(),
        pending_writes: String::new(),
    }
}

pub(super) fn parse_html_fragment_for_element(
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
        pending_writes: String::new(),
    }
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
    /// The script node and kind the parse is paused at, if any.
    paused_script: Option<ScriptPause>,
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

    fn sink(&mut self) -> &WaveTreeSink {
        match self {
            StreamParser::Html(parser) => parser
                .tokenizer
                .sink
                .tree_sink()
                .expect("document parser has a tree sink"),
            StreamParser::Xml(parser) => &parser.tokenizer.sink.sink,
        }
    }

    fn put_document(&mut self, doc: Document) {
        self.sink().put_document(doc);
    }

    fn take_document(&mut self) -> Document {
        self.sink().take_document()
    }

    fn take_events(&mut self) -> Vec<ParseEvent> {
        self.sink().take_events()
    }

    /// Feed a chunk and stop at the first script end tag it completes.
    fn process_paused(&mut self, text: StrTendril) -> Option<ScriptPause> {
        match self {
            StreamParser::Html(parser) => parser.process_paused(text),
            StreamParser::Xml(parser) => {
                parser.process(text);
                None
            }
        }
    }

    /// Continue from a pause, stopping at the next script end tag.
    fn resume_paused(&mut self) -> Option<ScriptPause> {
        match self {
            StreamParser::Html(parser) => parser.resume_paused(),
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

    /// Take the live document out of the parser while the caller owns it between feeds.
    pub fn take_document(&mut self) -> Document {
        self.parser.take_document()
    }

    /// Give the live document back to the parser for the next feed.
    pub fn put_document(&mut self, doc: Document) {
        self.parser.put_document(doc);
    }

    /// Take the element and closed-style events of the feeds since the last call.
    pub fn take_events(&mut self) -> Vec<ParseEvent> {
        self.parser.take_events()
    }

    /// Mark nodes that later feeds add as script mutations do.
    pub fn mark_mutations(&mut self) {
        self.parser.sink().start_marking();
    }

    /// Feed bytes and pause at the first script end tag the chunk completes, returning its node
    /// and kind. Input after the script stays queued for [`ParseStream::resume`].
    pub fn feed_paused(&mut self, bytes: &[u8]) -> Option<ScriptPause> {
        self.pause_at_scripts = true;
        if bytes.is_empty() {
            return self.paused_script;
        }
        let script = self.feed_bytes(bytes);
        self.paused_script = script;
        script
    }

    /// Continue a paused parse, pausing at the next script end tag. `None` means the
    /// buffered input is exhausted.
    pub fn resume(&mut self) -> Option<ScriptPause> {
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

    /// Feed bytes, returning the script pause the tokenizer stopped at, if any.
    fn feed_bytes(&mut self, bytes: &[u8]) -> Option<ScriptPause> {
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
    fn push_text(&mut self, text: &str) -> Option<ScriptPause> {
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

impl Document {
    /// Remove the pending sheet entries of `open` while a resolve runs, so a `<style>` still
    /// receiving text is not applied before its end tag. Returns them to restore afterwards.
    pub fn hold_pending_styles(&mut self, open: &[NodeId]) -> Vec<NodeId> {
        let Some(rare) = self.rare_doc.as_mut() else {
            return Vec::new();
        };
        let pending = &mut rare.pending_style_elements;
        let mut held = Vec::new();
        let mut index = 0;
        while index < pending.len() {
            if open.contains(&pending[index]) {
                held.push(pending.remove(index));
            } else {
                index += 1;
            }
        }
        held
    }

    /// Put back the entries that [`Document::hold_pending_styles`] took out.
    pub fn restore_pending_styles(&mut self, held: Vec<NodeId>) {
        if !held.is_empty() {
            self.rare_doc_mut().pending_style_elements.extend(held);
        }
    }

    /// Call `f` with the `@font-face` descriptors of the sheets owned by `owner`.
    pub fn for_each_owner_font_face(
        &self,
        owner: NodeId,
        mut f: impl FnMut(&style::font_face::Descriptors),
    ) {
        let mut guard = None;
        for entry in &self.author_stylesheets {
            if entry.owner != Some(owner) || entry.disabled || !entry.has_font_face {
                continue;
            }
            let guard = guard.get_or_insert_with(|| self.shared_lock.read());
            let contents = entry.sheet.contents.read_with(guard);
            for rule in contents.rules(guard) {
                if let style::stylesheets::CssRule::FontFace(rule) = rule {
                    let rule = rule.read_with(guard);
                    f(&rule.descriptors);
                }
            }
        }
    }
}

/// Classify a script end tag, or `None` when it is inert inside a template.
fn classify_script(doc: &Document, id: NodeId) -> Option<ScriptKind> {
    let element = doc.element(id)?;
    let is_svg = element.ns().is_svg();
    if *doc.tag_name(element) != local_name!("script") || (!element.ns().is_html() && !is_svg) {
        return None;
    }
    let mut ancestor = doc.links(id).and_then(|links| links.parent);
    while let Some(node) = ancestor {
        if doc.html_tag(node) == Some(&local_name!("template")) {
            return None;
        }
        ancestor = doc.links(node).and_then(|links| links.parent);
    }
    Some(script_kind(doc, id, is_svg))
}

fn script_kind(doc: &Document, id: NodeId, is_svg: bool) -> ScriptKind {
    let mut special = None;
    if let Some(value) = doc.attr(id, &local_name!("type")) {
        let trimmed = value.trim();
        if !is_svg && trimmed.eq_ignore_ascii_case("module") {
            special = Some(ScriptKind::Module);
        } else if !is_svg && trimmed.eq_ignore_ascii_case("importmap") {
            special = Some(ScriptKind::ImportMap);
        } else if !is_classic_script_type(value) {
            return ScriptKind::NotRunType;
        }
    } else if !is_svg {
        if let Some(language) = doc.attr(id, &local_name!("language")) {
            if !language.is_empty() && !is_classic_script_type(&format!("text/{language}")) {
                return ScriptKind::NotRunLanguage;
            }
        }
    }
    let source = if is_svg {
        doc.attr(id, &local_name!("href"))
            .or_else(|| doc.attr_ns(id, NamespaceId::XLink, &local_name!("href")))
    } else {
        doc.attr(id, &local_name!("src"))
    };
    if source == Some("") {
        return ScriptKind::NotRunEmptySrc;
    }
    if source.is_none() && doc.text_content(id).is_empty() {
        return ScriptKind::NotRunNoSource;
    }
    if let Some(kind) = special {
        return kind;
    }
    if !is_svg && doc.attr(id, &local_name!("nomodule")).is_some() {
        return ScriptKind::NotRunNoModule;
    }
    if !is_svg {
        if let (Some(for_value), Some(event_value)) = (
            doc.attr(id, &local_name!("for")),
            doc.attr(id, &local_name!("event")),
        ) {
            let event = event_value.trim();
            if !for_value.trim().eq_ignore_ascii_case("window")
                || !(event.eq_ignore_ascii_case("onload") || event.eq_ignore_ascii_case("onload()"))
            {
                return ScriptKind::NotRunForEvent;
            }
        }
    }
    if source.is_some() && doc.attr(id, &local_name!("async")).is_some() {
        return ScriptKind::Async;
    }
    if source.is_some() && !is_svg && doc.attr(id, &local_name!("defer")).is_some() {
        return ScriptKind::Defer;
    }
    ScriptKind::BlockingClassic
}

fn is_classic_script_type(value: &str) -> bool {
    const JS_MIME_TYPES: &str = concat!(
        "application/ecmascript application/javascript application/x-ecmascript ",
        "application/x-javascript text/ecmascript text/javascript text/javascript1.0 ",
        "text/javascript1.1 text/javascript1.2 text/javascript1.3 text/javascript1.4 ",
        "text/javascript1.5 text/jscript text/livescript text/x-ecmascript text/x-javascript"
    );
    let kind = value.trim();
    kind.is_empty()
        || JS_MIME_TYPES
            .split(' ')
            .any(|mime| kind.eq_ignore_ascii_case(mime))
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
