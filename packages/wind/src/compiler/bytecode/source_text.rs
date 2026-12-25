// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source text recorded on chunks for `Function.prototype.toString` and stack traces.

use std::sync::{Arc, Weak};

use crate::error::Span;

use super::{Chunk, ChunkArena, ChunkMark};

/// Shared immutable script source text. Wrapping `Box<str>` lets an owned `String` or
/// promoted `Box<str>` move its buffer straight into the `Arc` without copying.
pub type SourceText = Arc<Box<str>>;
pub(crate) type WeakSourceText = Weak<Box<str>>;

/// Wraps an owned `String` in `SourceText`, reusing its buffer in place when `len == cap`.
/// Avoids allocating a second copy and leaving a freed hole behind when scripts run.
#[inline]
pub fn source_text_from_string(source: String) -> SourceText {
    Arc::new(source.into_boxed_str())
}

/// Copies borrowed `source` once into `SourceText` for callers that only hold `&str`.
/// Shared chunks and lazy entries reference this single allocation without a second copy.
#[inline]
pub fn source_text_from_str(source: &str) -> SourceText {
    Arc::new(Box::<str>::from(source))
}

impl Chunk {
    /// Slices the recorded source text for this chunk's function span.
    pub fn source_text(&self) -> Option<&str> {
        let (source, span) = self.text.as_ref()?;
        if span.start == span.end {
            return None;
        }
        source.get(span.start as usize..span.end as usize)
    }
}

/// Script code without functions keeps a source up to this size for the lines in stacks. A
/// longer one is mostly data, which nothing else needs once it has run.
const MAX_LONE_SOURCE_BYTES: usize = 64 * 1024;

impl ChunkArena {
    /// Records `source` and the function span for resident chunks added after `mark`.
    pub fn set_source_text(&mut self, mark: ChunkMark, source: &SourceText) {
        let has_functions = self
            .pending_text
            .get(mark.1..)
            .is_some_and(|pending| pending.iter().any(|&(_, span)| is_function_text(span)));
        if !has_functions && source.len() > MAX_LONE_SOURCE_BYTES {
            return;
        }
        self.update_since(mark, |chunk| {
            if !matches!(chunk.storage, super::ChunkStorage::Freed(_)) {
                chunk.text = Some((Arc::clone(source), Span::default()));
            }
        });
        let len = self.pending_text.len();
        for at in mark.1.min(len)..len {
            let (id, span) = self.pending_text[at];
            if let Some(chunk) = self.get_mut(id) {
                chunk.text = Some((Arc::clone(source), span));
            }
        }
        self.pending_text.truncate(mark.1);
        if self.pending_text.is_empty() {
            self.pending_text = Vec::new();
        }
    }
}

pub(super) fn is_function_text(span: Span) -> bool {
    span.end > span.start && span.end != u32::MAX
}
