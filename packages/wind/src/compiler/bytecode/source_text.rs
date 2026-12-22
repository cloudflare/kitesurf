// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source text recorded on chunks for `Function.prototype.toString` and stack traces.

use std::sync::Arc;

use crate::error::Span;

use super::{Chunk, ChunkArena, ChunkStorage};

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
    /// Records `source` and the function span for resident chunks at or after `first`.
    pub fn set_source_text(&mut self, first: usize, source: &Arc<str>) {
        let new = || self.chunks.iter().skip(first).map(|chunk| &chunk.storage);
        let has_functions = new().any(|storage| match storage {
            ChunkStorage::Resident(body) => is_function_text(body.text_span),
            _ => false,
        });
        if !has_functions && source.len() > MAX_LONE_SOURCE_BYTES {
            return;
        }
        for chunk in self.chunks.iter_mut().skip(first) {
            let ChunkStorage::Resident(body) = &chunk.storage else {
                continue;
            };
            let span = if is_function_text(body.text_span) {
                body.text_span
            } else {
                Span::default()
            };
            chunk.text = Some((Arc::clone(source), span));
        }
    }
}

fn is_function_text(span: Span) -> bool {
    span.end > span.start && span.end != u32::MAX
}
