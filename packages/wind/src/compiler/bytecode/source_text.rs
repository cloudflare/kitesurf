// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source text recorded on chunks for `Function.prototype.toString` and stack traces.

use std::sync::Arc;

use crate::error::Span;

use super::{Chunk, ChunkArena, ChunkMark};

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
pub(crate) const MAX_LONE_SOURCE_BYTES: usize = 64 * 1024;

impl ChunkArena {
    /// Records `source` and the function span for resident chunks added after `mark`.
    pub fn set_source_text(&mut self, mark: ChunkMark, source: &Arc<str>) {
        let mut new = self.since(mark).iter().filter_map(|&id| self.get(id));
        let has_functions = new.any(|chunk| {
            let body = chunk.as_resident();
            body.is_some_and(|body| is_function_text(body.text_span))
        });
        if !has_functions && source.len() > MAX_LONE_SOURCE_BYTES {
            return;
        }
        self.update_since(mark, |chunk| {
            let Some(span) = chunk.as_resident().map(|body| body.text_span) else {
                return;
            };
            let span = if is_function_text(span) {
                span
            } else {
                Span::default()
            };
            chunk.text = Some((Arc::clone(source), span));
        });
    }
}

pub(crate) fn is_function_text(span: Span) -> bool {
    span.end > span.start && span.end != u32::MAX
}
