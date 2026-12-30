// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Token sink bridge shared by HTML parsing and document scanning.

use std::borrow::Cow;
use std::rc::Rc;

use html5ever::interface::TreeSink;
use html5ever::tokenizer::{Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts};
use html5ever::tree_builder::TreeBuilder;
use html5ever::LocalName;
use smallvec::SmallVec;

use crate::Document;

use super::sink::{WaveHandle, WaveTreeSink};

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

    pub(super) fn parse_error(&self, desc: Cow<'static, str>) {
        match self {
            SharedSink::Tree(tb) => tb.sink.parse_error(desc),
            SharedSink::External(handler) => {
                let _ = handler.process_token(Token::ParseError(desc), 0);
            }
        }
    }

    pub(super) fn finish_tree(self) -> Box<Document> {
        match self {
            SharedSink::Tree(tb) => {
                let tb = *tb;
                tb.sink.finish()
            }
            SharedSink::External(_) => unreachable!("external sink has no document"),
        }
    }

    /// The tree sink of a document parser, or `None` for an external token handler.
    pub(super) fn tree_sink(&self) -> Option<&WaveTreeSink> {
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
