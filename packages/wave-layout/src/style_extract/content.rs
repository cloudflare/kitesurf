// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generated content pieces and their joined text.
use crate::sand_style::counter_styles::CounterStyleRef;

/// One evaluated piece of a CSS `content` property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentPiece {
    String(String),
    Image(String),
    Counter {
        name: String,
        style: CounterStyleRef,
    },
    Counters {
        name: String,
        separator: String,
        style: CounterStyleRef,
    },
    OpenQuote,
    CloseQuote,
    NoOpenQuote,
    NoCloseQuote,
}

/// The concatenated string content, stored only when one string piece does not already hold it.
#[cold]
#[inline(never)]
pub(crate) fn content_join_text(pieces: &[ContentPiece]) -> Option<String> {
    match pieces {
        [ContentPiece::String(_)] => None,
        [] => Some(String::new()),
        _ => {
            let mut text = String::new();
            for piece in pieces {
                if let ContentPiece::String(value) = piece {
                    text.push_str(value);
                }
            }
            Some(text)
        }
    }
}
