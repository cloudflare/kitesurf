// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Incremental builder of one stylesheet's rule index from chunks of CSS text.

use crate::limits::StyleLimits;
use crate::syntax::sheet_cutter::SheetCutter;

use super::{scan_leading_into, scan_stylesheet_fast, FastRule};

pub(crate) struct StagedChunk {
    pub(crate) text: Box<str>,
    pub(crate) rules: Vec<FastRule>,
}

pub struct SheetIndex {
    pub(crate) chunks: Vec<StagedChunk>,
    pub(crate) namespaces: Vec<String>,
    pub(crate) len: usize,
}

pub struct SheetBuilder {
    limits: StyleLimits,
    cutter: SheetCutter,
    held: Vec<u8>,
    leading: bool,
    index: SheetIndex,
}

impl SheetBuilder {
    pub fn new(limits: StyleLimits) -> Self {
        Self {
            limits,
            cutter: SheetCutter::new(),
            held: Vec::new(),
            leading: true,
            index: SheetIndex {
                chunks: Vec::new(),
                namespaces: Vec::new(),
                len: 0,
            },
        }
    }

    /// Adds complete top-level rules in `chunk` to the staged index, keeping only the tail;
    /// bytes of a split UTF-8 character wait for the next chunk.
    pub fn push(&mut self, chunk: &[u8]) {
        let mut buf = std::mem::take(&mut self.held);
        buf.extend_from_slice(chunk);
        match std::str::from_utf8(&buf) {
            Ok(text) => {
                self.feed(text);
                buf.clear();
            }
            Err(error) if error.error_len().is_none() => {
                let valid = error.valid_up_to();
                if valid > 0 {
                    if let Ok(text) = std::str::from_utf8(&buf[..valid]) {
                        self.feed(text);
                    }
                    buf.drain(..valid);
                }
            }
            Err(_) => {
                let text = String::from_utf8_lossy(&buf).into_owned();
                self.feed(&text);
                buf.clear();
            }
        }
        self.held = buf;
    }

    /// Finishes the sheet with CSS error recovery for an unclosed block.
    pub fn finish(self) -> SheetIndex {
        let Self {
            limits,
            mut cutter,
            held,
            mut leading,
            mut index,
        } = self;
        if !held.is_empty() {
            let text = String::from_utf8_lossy(&held).into_owned();
            if let Some(piece) = cutter.push(&text) {
                process_piece(&piece, &limits, &mut leading, &mut index);
            }
        }
        let tail = cutter.finish();
        if !tail.is_empty() {
            process_piece(&tail, &limits, &mut leading, &mut index);
        }
        index
    }

    fn feed(&mut self, text: &str) {
        if let Some(piece) = self.cutter.push(text) {
            process_piece(&piece, &self.limits, &mut self.leading, &mut self.index);
        }
    }
}

fn process_piece(piece: &str, limits: &StyleLimits, leading: &mut bool, index: &mut SheetIndex) {
    index.len += piece.len();
    if *leading {
        let mut spans = Vec::new();
        *leading = scan_leading_into(piece, &mut spans);
        for span in spans {
            index.namespaces.push(span.slice(piece).to_owned());
        }
    }
    let mut keep = |_: &str, _: &str| true;
    let rules = scan_stylesheet_fast(piece, limits, &mut keep);
    if !rules.is_empty() {
        index.chunks.push(StagedChunk {
            text: piece.into(),
            rules,
        });
    }
}

#[cfg(test)]
mod tests;
