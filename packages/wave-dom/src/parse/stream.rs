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
use html5ever::{ParseOpts, TokenizerResult};

use crate::{Document, InlineStyleCache, NodeId, Viewport};

use super::entry::{finish_parsed, html_parse_opts, parse_document_base, xml_parse_opts};
use super::sink::{ParseEvent, WaveHandle, WaveTreeSink};
use super::tokenizer::{SharedSink, SharedTokenizer, shared_tokenizer};

pub(super) struct HtmlParser {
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

pub(super) fn parse_html_document(sink: WaveTreeSink, opts: ParseOpts) -> HtmlParser {
    let tb: TreeBuilder<WaveHandle, WaveTreeSink> = TreeBuilder::new(sink, opts.tree_builder);
    let tokenizer = shared_tokenizer(SharedSink::Tree(Box::new(tb)), opts.tokenizer);
    HtmlParser {
        tokenizer,
        input_buffer: BufferQueue::default(),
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
